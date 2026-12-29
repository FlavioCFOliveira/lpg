//! The statistics and the report of a competition (TS-30 Benchmark
//! framework, Statistics and Correctness; rmp #121). Pure functions over
//! parsed results files, so that the tests feed them fixed inputs.
//!
//! Ported from luceneutil @ `0617f58` (Apache-2.0, Copyright the
//! luceneutil authors; <https://github.com/mikemccand/luceneutil>):
//!
//! * inside one process (`src/python/benchUtil.py:73-86`, `agg` `:759`):
//!   the first `warm.skip` runs of a task dropped (`WARM_SKIP = 3`), the
//!   slowest `slow.skip.pct` % dropped (`SLOW_SKIP_PCT = 10`, `int()` of
//!   the share), the median of the rest (`SELECT = "median"`), and a
//!   category's value as the mean of its tasks' medians; the time warmup
//!   and winddown (`compute_qps` `:1380-1400`: runs that end before the
//!   first start + `DISCARD_QPS_WARMUP_SEC`, or after the winddown);
//! * across processes: min, max, mean and sample standard deviation
//!   (`stats` `:887`);
//! * the significance test (`:1510-1533`): pooled standard deviation and
//!   *t*, significant at *p* ≤ 0.05, and no test (*p* = 1) when both
//!   standard deviations are 0 or the sample counts differ; the percentage
//!   difference with its range (`:1558-1572`). luceneutil's
//!   *p* = 1 − erf(*t*/√2) is the normal tail; here *p* is the two-sided
//!   Student *t* tail with *df* = 2*n* − 2, the distribution of that
//!   statistic ([`student_t_two_sided`]; rmp #273, which amends the rmp
//!   #121 DECISION: at 3-5 process iterations the normal tail was 2-2.6x
//!   too small, rmp #259 FINDING FD3);
//! * result verification (`verifySame` `:210`; `agg` `:859`): equal results
//!   across competitors, else the comparison fails.
//!
//! Differences, each recorded in the rmp #121 DECISION:
//!
//! * The compared value is the time per run (and the CPU, heap and I/O
//!   figures of the same runs), lower is better; luceneutil compares QPS
//!   (1000 / ms). The range is printed low–high, from
//!   ((*m*c − *s*c) − (*m*b + *s*b)) / (*m*b + *s*b) to
//!   ((*m*c + *s*c) − (*m*b − *s*b)) / (*m*b − *s*b).
//! * A task with no more than `warm.skip` runs in a process keeps all of
//!   them and is marked (luceneutil raises: its search tasks always repeat).
//! * The winddown is per task: when several framework threads ran the
//!   task, runs that end after the first of those threads ran its last run
//!   of it are dropped (luceneutil: after the first thread found no task).
//! * The other metrics use the runs the time selection kept, each with its
//!   own median.
//! * Untested comparisons (luceneutil's *p* = 1) are printed "not tested"
//!   with their reason; a non-significant one "no significant difference"
//!   (Reporting honesty, rule 1).
//! * Probe guards (rmp #276), as `run`'s report applies them: a time
//!   shorter than 100 empty probe intervals, or a CPU figure below 100 ×
//!   the probe's residual CPU, of either competitor's processes
//!   (their calibration), is not tested, with that reason; the header
//!   prints each competitor's probe residual and measured framework time
//!   between runs.
//! * Shared runs (rmp #271): a run that overlapped other tasks has no
//!   process-wide figure of its own, so every metric but its time is
//!   unavailable with [`SHARED_NOT_COMPARED`], and not compared.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde_json::{Value, json};

use crate::config::Config;
use crate::probes::Measure;

/// A metric. The compared ones ([`Metric::ALL`]) are costs, lower is
/// better, but for [`Metric::Throughput`]. The diagnosis figures ([`Metric::DIAGNOSIS`]: cache diagnosis,
/// rmp #192; hot spot attribution, rmp #193) are recorded in the history
/// and trended by `lpg-bench history --metric`, never compared as costs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Metric {
    /// Elapsed time of a run, ns.
    Time,
    /// Records of a run per second of its elapsed time (rmp #518); higher
    /// is better.
    Throughput,
    /// Process user + system CPU over the run, µs.
    Cpu,
    /// Heap bytes allocated.
    HeapBytes,
    /// Allocation count (reallocations included).
    Allocations,
    /// Peak live heap bytes above the live bytes at the run's start
    /// (rmp #275).
    HeapPeak,
    /// Bytes lpg read through its `Storage` (counting wrapper, every file
    /// kind; rmp #270).
    ReadBytes,
    /// Bytes lpg wrote through its `Storage` (counting wrapper, every file
    /// kind; rmp #270). `/proc/self/io` `write_bytes` charges whole
    /// page-cache folios (rmp #259 FINDING FD11), so it is not compared.
    WriteBytes,
    /// Reads and writes of the counting `Storage`.
    StorageOps,
    /// `sync_data` and `sync_dir` of the counting `Storage`.
    Syncs,
    /// Buffer-pool hit ratio, hits / (hits + faults) (rmp #192).
    PoolHitRatio,
    /// OS-cache hit ratio, 1 − read_bytes / rchar (rmp #192).
    OsHitRatio,
    /// Evictions per fault (rmp #192).
    EvictionsPerFault,
    /// The knee of a `CacheSweep`: its `memory.cap`, bytes (rmp #192).
    KneeCap,
    /// Cores used, CPU / elapsed (rmp #193).
    CoresUsed,
    /// Off-CPU share, OFF / (CPU + OFF) (rmp #193, #285, #308).
    OffCpuShare,
    /// Instructions per cycle (rmp #193).
    Ipc,
    /// Karp–Flatt serial fraction at the largest `concurrency` (rmp #193).
    KarpFlatt,
    /// Fitted growth exponent of time over the size rounds (rmp #193).
    GrowthExponent,
}

impl Metric {
    /// Every metric, in report order.
    pub const ALL: [Metric; 10] = [
        Metric::Time,
        Metric::Throughput,
        Metric::Cpu,
        Metric::HeapBytes,
        Metric::Allocations,
        Metric::HeapPeak,
        Metric::ReadBytes,
        Metric::WriteBytes,
        Metric::StorageOps,
        Metric::Syncs,
    ];

    /// The diagnosis figures, recorded and trended, not compared.
    pub const DIAGNOSIS: [Metric; 9] = [
        Metric::PoolHitRatio,
        Metric::OsHitRatio,
        Metric::EvictionsPerFault,
        Metric::KneeCap,
        Metric::CoresUsed,
        Metric::OffCpuShare,
        Metric::Ipc,
        Metric::KarpFlatt,
        Metric::GrowthExponent,
    ];

    /// Its name in files and on the command line.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Metric::PoolHitRatio => "pool_hit_ratio",
            Metric::OsHitRatio => "os_hit_ratio",
            Metric::EvictionsPerFault => "evictions_per_fault",
            Metric::KneeCap => "knee_cap_bytes",
            Metric::CoresUsed => "cores_used",
            Metric::OffCpuShare => "off_cpu_share",
            Metric::Ipc => "ipc",
            Metric::KarpFlatt => "karp_flatt",
            Metric::GrowthExponent => "growth_exponent",
            Metric::Time => "time_ns",
            Metric::Throughput => "records_per_s",
            Metric::Cpu => "cpu_us",
            Metric::HeapBytes => "heap_bytes",
            Metric::Allocations => "allocations",
            Metric::HeapPeak => "heap_peak_bytes",
            // Renamed from `read_bytes` and `write_bytes` (`/proc/self/io`,
            // another quantity) by rmp #270, so that no history trend
            // joins the two.
            Metric::ReadBytes => "storage_read_bytes",
            Metric::WriteBytes => "storage_write_bytes",
            Metric::StorageOps => "storage_ops",
            Metric::Syncs => "syncs",
        }
    }

    /// The metric of `name`.
    #[must_use]
    pub fn parse(name: &str) -> Option<Metric> {
        Metric::ALL
            .into_iter()
            .chain(Metric::DIAGNOSIS)
            .find(|m| m.name() == name)
    }

    /// Whether it is an I/O or durability figure ("tmpfs: not
    /// representative" on `tmpfs`).
    #[must_use]
    pub fn io(self) -> bool {
        matches!(
            self,
            Metric::ReadBytes
                | Metric::WriteBytes
                | Metric::StorageOps
                | Metric::Syncs
                | Metric::OsHitRatio
        )
    }

    /// The unit it is printed in.
    #[must_use]
    pub fn unit(self) -> &'static str {
        match self {
            Metric::Time | Metric::Cpu => "ms",
            Metric::Throughput => "1/s",
            Metric::HeapBytes | Metric::HeapPeak | Metric::ReadBytes | Metric::WriteBytes => "B",
            Metric::Allocations | Metric::StorageOps | Metric::Syncs => "count",
            Metric::KneeCap => "B",
            Metric::CoresUsed => "cores",
            Metric::PoolHitRatio
            | Metric::OsHitRatio
            | Metric::EvictionsPerFault
            | Metric::OffCpuShare
            | Metric::Ipc
            | Metric::KarpFlatt
            | Metric::GrowthExponent => "ratio",
        }
    }

    /// A stored value (ns, µs, bytes, counts) in the printed unit.
    #[must_use]
    pub fn shown(self, v: f64) -> f64 {
        match self {
            Metric::Time => v / 1e6,
            Metric::Cpu => v / 1e3,
            _ => v,
        }
    }

    /// A printed value with the precision of its unit.
    #[must_use]
    pub fn format(self, v: f64) -> String {
        match self {
            Metric::Time | Metric::Cpu => format!("{:.3}", self.shown(v)),
            m if Metric::DIAGNOSIS.contains(&m) && m != Metric::KneeCap => format!("{v:.3}"),
            _ => format!("{:.1}", self.shown(v)),
        }
    }
}

/// Records per second of elapsed time.
fn throughput(records: u64, elapsed_ns: u64) -> Measure<f64> {
    if records == 0 {
        return Err("the run counted no record".to_owned());
    }
    if elapsed_ns == 0 {
        return Err("no elapsed time".to_owned());
    }
    Ok(as_f64(records) * 1e9 / as_f64(elapsed_ns))
}

#[allow(clippy::cast_precision_loss)]
fn as_f64(v: u64) -> f64 {
    v as f64
}

/// One task run, read from a `task_stat` line of a results file.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    /// The task's report name.
    pub name: String,
    /// Its round.
    pub round: Option<u64>,
    /// Its label (category, task), when the task set one.
    pub label: Option<(String, String)>,
    /// The framework thread path.
    pub thread: String,
    /// Its run number, in start order.
    pub run: u64,
    /// Start, ns since the run started.
    pub start_ns: u64,
    /// Elapsed time, ns.
    pub elapsed_ns: u64,
    /// `ok`, `failed`, `refused` or `timed out`.
    pub outcome: String,
    /// The error of a run that did not complete.
    pub message: Option<String>,
    /// Whether its process-wide figures are shared with concurrent tasks.
    pub shared: bool,
    /// Window edges inside it read with two clocks and their measured
    /// CPU, ns (rmp #304, #346, [`crate::probes::FrameworkWork::clock_edges`]);
    /// 0 when its framework figure is unavailable.
    pub clock_edges: (u64, u64),
    /// Of its allocation figures, std's start-up allocations of framework
    /// threads, count and bytes (rmp #333, #337: `alloc.start_up_count`
    /// and `start_up_bytes`), or why they are not known.
    pub start_up: Measure<(u64, u64)>,
    /// Its metrics; an unavailable one carries the reason.
    pub metrics: BTreeMap<Metric, Measure<f64>>,
}

/// Why a shared run's process-wide metrics are not compared (rmp #271,
/// rmp #259 FINDING FD1).
pub const SHARED_NOT_COMPARED: &str = "a shared run: concurrent runs' process-wide deltas overlap, so its figure holds \
     the other runs' work too; the enclosing run holds them once (not compared, rmp #271)";

/// The reason of an unavailable figure `v`: its `unavailable` text, or
/// the text its `unavailable_ref` names in the run header's `reasons`
/// (`crate::results`, Compact task runs); `None` when `v` is not an
/// unavailable figure.
fn unavailable(v: &Value, reasons: Option<&Value>) -> Option<String> {
    if let Some(r) = v.get("unavailable") {
        return Some(r.as_str().map_or_else(|| r.to_string(), str::to_owned));
    }
    v.get("unavailable_ref")
        .map(|k| crate::results::reason_of(reasons, k))
}

/// The value at `path` under `v` as a number; an object with an
/// `unavailable` reason on the way gives that reason.
fn number(v: &Value, path: &[&str], reasons: Option<&Value>) -> Measure<f64> {
    field(v, path, reasons)?
        .as_f64()
        .ok_or_else(|| format!("{} is not a number", path.join(".")))
}

/// The value at `path` under `v` as an unsigned integer, as [`number`].
fn whole(v: &Value, path: &[&str], reasons: Option<&Value>) -> Measure<u64> {
    field(v, path, reasons)?
        .as_u64()
        .ok_or_else(|| format!("{} is not an unsigned integer", path.join(".")))
}

/// The value at `path` under `v`; an object with an `unavailable` reason
/// on the way gives that reason.
fn field<'v>(v: &'v Value, path: &[&str], reasons: Option<&Value>) -> Measure<&'v Value> {
    let mut cur = v;
    for (i, k) in path.iter().enumerate() {
        if let Some(r) = unavailable(cur, reasons) {
            return Err(r);
        }
        cur = cur
            .get(*k)
            .ok_or_else(|| format!("{} is not in the results file", path[..=i].join(".")))?;
    }
    if let Some(r) = unavailable(cur, reasons) {
        return Err(r);
    }
    Ok(cur)
}

/// The sum over the storage kinds of `fields`; a kind left out (all its
/// counts zero, `crate::results`, Compact task runs) adds nothing.
fn storage_sum(resources: &Value, fields: &[&str], reasons: Option<&Value>) -> Measure<f64> {
    let storage = resources
        .get("storage")
        .ok_or("resources.storage is not in the results file")?;
    if let Some(r) = unavailable(storage, reasons) {
        return Err(r);
    }
    let kinds = storage
        .get("kinds")
        .and_then(Value::as_object)
        .ok_or("resources.storage.kinds is not in the results file")?;
    let mut total = 0.0;
    for (kind, counts) in kinds {
        for f in fields {
            total += counts
                .get(*f)
                .and_then(Value::as_f64)
                .ok_or_else(|| format!("resources.storage.kinds.{kind}.{f} is not a number"))?;
        }
    }
    Ok(total)
}

impl Sample {
    /// Reads a `task_stat` line in the full form.
    ///
    /// # Errors
    ///
    /// A missing or malformed required field.
    pub fn from_json(v: &Value) -> Result<Sample, String> {
        Sample::from_json_in(v, &Value::Null)
    }

    /// Reads a `task_stat` line of the results file whose `run` line is
    /// `header`, in the full or the compact form (`crate::results`,
    /// Compact task runs): the same sample as from
    /// `crate::results::expand`ed line.
    ///
    /// # Errors
    ///
    /// A missing or malformed required field.
    pub fn from_json_in(v: &Value, header: &Value) -> Result<Sample, String> {
        let reasons = header.get("reasons");
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        let u = |k: &str| {
            v.get(k)
                .and_then(Value::as_u64)
                .ok_or_else(|| format!("task_stat without {k}"))
        };
        let null = Value::Null;
        let r = v.get("resources").unwrap_or(&null);
        let mut metrics = BTreeMap::new();
        metrics.insert(Metric::Time, Ok(as_f64(u("elapsed_ns")?)));
        metrics.insert(
            Metric::Throughput,
            u("records").and_then(|n| throughput(n, u("elapsed_ns")?)),
        );
        metrics.insert(
            Metric::Cpu,
            number(r, &["cpu", "user_us"], reasons)
                .and_then(|a| Ok(a + number(r, &["cpu", "sys_us"], reasons)?)),
        );
        metrics.insert(Metric::HeapBytes, number(r, &["alloc", "bytes"], reasons));
        metrics.insert(Metric::Allocations, number(r, &["alloc", "count"], reasons));
        // The peak above the run's start (rmp #275): the absolute peak
        // holds whatever the process kept live before the run.
        metrics.insert(
            Metric::HeapPeak,
            number(r, &["alloc", "peak_above_start_bytes"], reasons),
        );
        metrics.insert(Metric::ReadBytes, storage_sum(r, &["read_bytes"], reasons));
        metrics.insert(
            Metric::WriteBytes,
            storage_sum(r, &["write_bytes"], reasons),
        );
        metrics.insert(
            Metric::StorageOps,
            storage_sum(r, &["reads", "writes"], reasons),
        );
        metrics.insert(
            Metric::Syncs,
            storage_sum(r, &["sync_data"], reasons)
                .and_then(|a| Ok(a + number(r, &["storage", "sync_dir"], reasons)?)),
        );
        let shared = v.get("shared").and_then(Value::as_bool).unwrap_or(false);
        if shared {
            for (m, x) in &mut metrics {
                if *m != Metric::Time {
                    *x = Err(SHARED_NOT_COMPARED.to_owned());
                }
            }
        }
        Ok(Sample {
            name: s("name").ok_or("task_stat without name")?,
            round: v.get("round").and_then(Value::as_u64),
            label: s("category").zip(s("task")),
            thread: s("thread").unwrap_or_default(),
            run: u("run")?,
            start_ns: u("start_ns")?,
            elapsed_ns: u("elapsed_ns")?,
            outcome: s("outcome").ok_or("task_stat without outcome")?,
            message: s("message"),
            shared,
            clock_edges: {
                let f = |k: &str| {
                    r.get("framework")
                        .and_then(|f| f.get(k))
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                };
                (f("clock_edges"), f("clock_edge_ns"))
            },
            start_up: whole(r, &["alloc", "start_up_count"], reasons)
                .and_then(|n| Ok((n, whole(r, &["alloc", "start_up_bytes"], reasons)?))),
            metrics,
        })
    }

    /// The sample of a task run's statistics: the sample
    /// [`Sample::from_json`] reads from its `task_stat` line
    /// (`crate::results::stats_json`), without the line (rmp #264; the
    /// equality is tested).
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn from_stats(st: &crate::stats::TaskStats) -> Sample {
        let r = &st.resources;
        let alloc = |f: fn(&crate::probes::alloc::AllocDelta) -> Measure<f64>| {
            r.alloc.as_ref().map_err(Clone::clone).and_then(f)
        };
        let storage = |f: fn(&crate::probes::storage::KindCounts) -> u64| {
            r.storage
                .as_ref()
                .map_err(Clone::clone)
                .map(|s| s.kinds.iter().map(|k| f(k) as f64).sum::<f64>())
        };
        let mut metrics = BTreeMap::new();
        metrics.insert(Metric::Time, Ok(as_f64(st.elapsed_ns)));
        metrics.insert(Metric::Throughput, throughput(st.records, st.elapsed_ns));
        metrics.insert(
            Metric::Cpu,
            r.cpu
                .as_ref()
                .map_err(Clone::clone)
                .map(|c| c.user_us as f64 + c.sys_us as f64),
        );
        metrics.insert(Metric::HeapBytes, alloc(|a| Ok(as_f64(a.bytes))));
        metrics.insert(Metric::Allocations, alloc(|a| Ok(as_f64(a.count))));
        metrics.insert(
            Metric::HeapPeak,
            alloc(|a| a.peak_above_start_measured().map(as_f64)),
        );
        metrics.insert(Metric::ReadBytes, storage(|k| k.read_bytes));
        metrics.insert(Metric::WriteBytes, storage(|k| k.write_bytes));
        metrics.insert(Metric::StorageOps, storage(|k| k.reads + k.writes));
        metrics.insert(
            Metric::Syncs,
            storage(|k| k.syncs)
                .and_then(|a| Ok(a + as_f64(r.storage.as_ref().map_err(Clone::clone)?.sync_dir))),
        );
        if st.shared {
            for (m, x) in &mut metrics {
                if *m != Metric::Time {
                    *x = Err(SHARED_NOT_COMPARED.to_owned());
                }
            }
        }
        Sample {
            name: st.name.clone(),
            round: st.round.map(|r| r as u64),
            label: st
                .label
                .as_ref()
                .map(|l| (l.category.clone(), l.task.clone())),
            thread: st.thread.clone(),
            run: st.run_num,
            start_ns: st.start_ns,
            elapsed_ns: st.elapsed_ns,
            outcome: st.outcome.kind().to_owned(),
            message: st.outcome.message().map(str::to_owned),
            shared: st.shared,
            clock_edges: r
                .framework
                .as_ref()
                .map_or((0, 0), |f| (f.clock_edges, f.clock_edge_ns)),
            start_up: r
                .alloc
                .as_ref()
                .map_err(Clone::clone)
                .and_then(crate::probes::alloc::AllocDelta::start_up),
            metrics,
        }
    }

    /// Whether the run completed.
    #[must_use]
    pub fn ok(&self) -> bool {
        self.outcome == "ok"
    }

    fn end_ns(&self) -> u64 {
        self.start_ns.saturating_add(self.elapsed_ns)
    }

    fn base_key(&self) -> String {
        match &self.label {
            Some((c, t)) => format!("{} [{c}: {t}]", self.name),
            None => self.name.clone(),
        }
    }
}

/// The task key of each sample: the name, with the label when the task set
/// one, and the round when the samples of that key span several rounds.
#[must_use]
pub fn keys(samples: &[Sample]) -> Vec<String> {
    let mut rounds: BTreeMap<String, BTreeSet<Option<u64>>> = BTreeMap::new();
    for s in samples {
        rounds.entry(s.base_key()).or_default().insert(s.round);
    }
    samples
        .iter()
        .map(|s| {
            let b = s.base_key();
            if rounds[&b].len() > 1 {
                let r = s.round.map_or_else(|| "-".to_owned(), |r| r.to_string());
                format!("{b} (round {r})")
            } else {
                b
            }
        })
        .collect()
}

/// The task-file and results lines of one process.
#[derive(Debug, Clone, Default)]
pub struct ProcessResults {
    /// The task runs.
    pub samples: Vec<Sample>,
    /// The result checks, by key.
    pub checks: BTreeMap<String, String>,
    /// The checks left out of `checks`: reads of data that several threads
    /// wrote at once ([`crate::ext::RunExt::unordered_from`]), which
    /// another process need not hold at the same data version.
    pub unordered: usize,
    /// The `run` header line.
    pub header: Value,
    /// The cache diagnosis and attribution of the process
    /// ([`crate::history::diagnosis`]).
    pub diagnosis: Value,
    /// The `end` line (the measured framework time between runs, rmp
    /// #272).
    pub end: Value,
}

impl ProcessResults {
    /// Reads the lines of a results file.
    ///
    /// # Errors
    ///
    /// A malformed line, or a file without a `run` header.
    pub fn from_lines(lines: &[Value]) -> Result<ProcessResults, String> {
        let mut out = ProcessResults::default();
        for l in lines {
            out.take_line(l)?;
        }
        if out.header.is_null() {
            return Err("the results file has no run line".to_owned());
        }
        out.diagnosis = crate::history::diagnosis(lines);
        Ok(out)
    }

    /// Reads the results file at `path` one line at a time; returns the
    /// results and the lines that are neither a task run nor a check
    /// (`run`, `end`, the cache, sweep and attribution lines), which stay
    /// small whatever the run's length.
    ///
    /// # Errors
    ///
    /// As [`ProcessResults::from_lines`], and an unreadable file.
    pub fn from_file(path: &std::path::Path) -> Result<(ProcessResults, Vec<Value>), String> {
        let mut out = ProcessResults::default();
        let mut rest = Vec::new();
        crate::results::for_each_line(path, |l| {
            out.take_line(&l)?;
            if !matches!(
                l.get("type").and_then(Value::as_str),
                Some("task_stat" | "check")
            ) {
                rest.push(l);
            }
            Ok(())
        })?;
        if out.header.is_null() {
            return Err("the results file has no run line".to_owned());
        }
        out.diagnosis = crate::history::diagnosis(&rest);
        Ok((out, rest))
    }

    /// Takes one line of a results file into `self`; a task run is read
    /// with the reasons of the `run` line taken before it.
    pub(crate) fn take_line(&mut self, l: &Value) -> Result<(), String> {
        match l.get("type").and_then(Value::as_str) {
            Some("run") => self.header = l.clone(),
            Some("end") => self.end = l.clone(),
            Some("task_stat") => self.samples.push(Sample::from_json_in(l, &self.header)?),
            Some("check") => {
                let k = l
                    .get("key")
                    .and_then(Value::as_str)
                    .ok_or("check without key")?;
                let v = l
                    .get("value")
                    .and_then(Value::as_str)
                    .ok_or("check without value")?;
                if l.get("unordered_writes") == Some(&Value::Bool(true)) {
                    self.unordered += 1;
                } else {
                    self.checks.insert(k.to_owned(), v.to_owned());
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// The noise warnings of the process's environment.
    #[must_use]
    pub fn warnings(&self) -> Vec<String> {
        self.header["environment"]["warnings"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Whether its work directory was on `tmpfs`.
    #[must_use]
    pub fn tmpfs(&self) -> bool {
        self.header["environment"]["tmpfs_not_representative"]
            .as_bool()
            .unwrap_or(false)
    }

    /// The `lpg` commit its binary was built from.
    #[must_use]
    pub fn commit(&self) -> String {
        self.header["environment"]["lpg_commit"]
            .as_str()
            .unwrap_or("unavailable: no lpg_commit in the results file")
            .to_owned()
    }
}

/// The in-process selection parameters (TS-30 Properties).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InProcess {
    /// `warmup.sec`, as ns.
    pub warmup_ns: u64,
    /// `warm.skip`.
    pub warm_skip: usize,
    /// `slow.skip.pct`.
    pub slow_skip_pct: f64,
}

impl InProcess {
    /// luceneutil's defaults: 5 s, 3 runs, 10 %.
    pub const DEFAULT: InProcess = InProcess {
        warmup_ns: 5_000_000_000,
        warm_skip: 3,
        slow_skip_pct: 10.0,
    };

    /// The parameters of `config`, luceneutil's defaults where unset.
    ///
    /// # Errors
    ///
    /// A value that does not parse, or is negative.
    pub fn from_config(config: &Config) -> Result<InProcess, String> {
        let warmup: f64 = config.get("warmup.sec", 5.0).map_err(|e| e.to_string())?;
        let pct: f64 = config
            .get("slow.skip.pct", 10.0)
            .map_err(|e| e.to_string())?;
        if !(warmup >= 0.0 && warmup.is_finite()) {
            return Err(format!(
                "warmup.sec must be a number of seconds >= 0, got {warmup}"
            ));
        }
        if !(0.0..100.0).contains(&pct) {
            return Err(format!("slow.skip.pct must be in [0, 100), got {pct}"));
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let warmup_ns = (warmup * 1e9) as u64;
        Ok(InProcess {
            warmup_ns,
            warm_skip: config.get("warm.skip", 3usize).map_err(|e| e.to_string())?,
            slow_skip_pct: pct,
        })
    }
}

/// Runs dropped from a task's selection, by cause (Reporting honesty,
/// rule 2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Dropped {
    /// Ended before the first start + `warmup.sec`.
    pub warmup: u64,
    /// Ended after the winddown.
    pub winddown: u64,
    /// The first `warm.skip` runs.
    pub warm_skip: u64,
    /// The slowest `slow.skip.pct`.
    pub slow_skip: u64,
}

impl Dropped {
    fn add(&mut self, o: &Dropped) {
        self.warmup += o.warmup;
        self.winddown += o.winddown;
        self.warm_skip += o.warm_skip;
        self.slow_skip += o.slow_skip;
    }

    /// All dropped runs.
    #[must_use]
    pub fn total(&self) -> u64 {
        self.warmup + self.winddown + self.warm_skip + self.slow_skip
    }
}

/// A task's value in one process.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskValue {
    /// Its category, when its runs carry a label.
    pub category: Option<String>,
    /// Completed runs.
    pub runs: u64,
    /// Runs kept after the drops.
    pub kept: u64,
    /// Failed, refused or timed-out runs.
    pub failed: u64,
    /// The drops.
    pub dropped: Dropped,
    /// Whether `warm.skip` was not applied (no more than `warm.skip` runs).
    pub warm_skip_not_applied: bool,
    /// Whether a kept run's figures were shared with concurrent tasks.
    pub shared: bool,
    /// The window edges read with two clocks, and their measured CPU, ns,
    /// of the kept run with the most (rmp #304, #346).
    pub clock_edges: (u64, u64),
    /// The start-up allocations (count, bytes) of the kept run with the
    /// most (rmp #333, #337), or why a kept run's are not known.
    pub start_up: Measure<(u64, u64)>,
    /// The median of each metric over the kept runs; unavailable with the
    /// reason, also when no run was kept.
    pub values: BTreeMap<Metric, Measure<f64>>,
}

/// A run that did not complete.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Failure {
    /// The task key.
    pub task: String,
    /// `failed`, `refused` or `timed out`.
    pub outcome: String,
    /// The error.
    pub message: String,
}

/// The values of one process.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProcessSummary {
    /// Per task key.
    pub tasks: BTreeMap<String, TaskValue>,
    /// Per category: the mean of its tasks' medians, per metric.
    pub categories: BTreeMap<String, BTreeMap<Metric, Measure<f64>>>,
    /// The runs that did not complete.
    pub failures: Vec<Failure>,
}

/// The median of `v` (luceneutil `agg`): the middle value, or the mean of
/// the two middle values.
#[must_use]
pub fn median(v: &mut [f64]) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let mid = v.len() / 2;
    Some(if v.len().is_multiple_of(2) {
        f64::midpoint(v[mid - 1], v[mid])
    } else {
        v[mid]
    })
}

/// Selects and aggregates the runs of one process (module documentation).
#[must_use]
pub fn summarize(samples: &[Sample], p: &InProcess) -> ProcessSummary {
    let keys = keys(samples);
    let first = samples.iter().map(|s| s.start_ns).min().unwrap_or(0);
    let keep_after = first.saturating_add(p.warmup_ns);
    let mut groups: BTreeMap<&str, Vec<&Sample>> = BTreeMap::new();
    let mut out = ProcessSummary::default();
    let mut failed: BTreeMap<&str, u64> = BTreeMap::new();
    for (s, k) in samples.iter().zip(keys.iter()) {
        if s.ok() {
            groups.entry(k).or_default().push(s);
        } else {
            *failed.entry(k).or_default() += 1;
            out.failures.push(Failure {
                task: k.clone(),
                outcome: s.outcome.clone(),
                message: s.message.clone().unwrap_or_default(),
            });
        }
    }
    for k in failed.keys() {
        groups.entry(k).or_default();
    }
    for (key, mut runs) in groups {
        runs.sort_by_key(|s| (s.start_ns, s.run));
        let mut d = Dropped::default();
        let total = runs.len() as u64;
        // Winddown: with several threads, the first thread's last end.
        let mut last_end: BTreeMap<&str, u64> = BTreeMap::new();
        for s in &runs {
            let e = last_end.entry(&s.thread).or_default();
            *e = (*e).max(s.end_ns());
        }
        let winddown = (last_end.len() > 1).then(|| last_end.values().copied().min().unwrap_or(0));
        let mut kept: Vec<&Sample> = Vec::with_capacity(runs.len());
        for s in runs {
            if s.end_ns() < keep_after {
                d.warmup += 1;
            } else if winddown.is_some_and(|w| s.end_ns() > w) {
                d.winddown += 1;
            } else {
                kept.push(s);
            }
        }
        let warm_skip_not_applied = kept.len() <= p.warm_skip && !kept.is_empty();
        if kept.len() > p.warm_skip {
            kept.drain(..p.warm_skip);
            d.warm_skip = p.warm_skip as u64;
        }
        kept.sort_by_key(|s| s.elapsed_ns);
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss
        )]
        let skip = (kept.len() as f64 * p.slow_skip_pct / 100.0) as usize;
        if skip > 0 {
            kept.truncate(kept.len() - skip);
            d.slow_skip = skip as u64;
        }
        let mut values = BTreeMap::new();
        for m in Metric::ALL {
            let v = if kept.is_empty() {
                Err(if total == 0 {
                    "no completed run".to_owned()
                } else {
                    format!(
                        "no run kept: {total} completed, {} ended within warmup.sec, {} after the winddown",
                        d.warmup, d.winddown
                    )
                })
            } else {
                let mut xs = Vec::with_capacity(kept.len());
                let mut err = None;
                for s in &kept {
                    match &s.metrics[&m] {
                        Ok(x) => xs.push(*x),
                        Err(e) => {
                            err = Some(e.clone());
                            break;
                        }
                    }
                }
                match err {
                    Some(e) => Err(e),
                    None => median(&mut xs).ok_or_else(|| "no value".to_owned()),
                }
            };
            values.insert(m, v);
        }
        let category = kept
            .first()
            .and_then(|s| s.label.as_ref())
            .map(|(c, _)| c.clone());
        out.tasks.insert(
            key.to_owned(),
            TaskValue {
                category,
                runs: total,
                kept: kept.len() as u64,
                failed: failed.get(key).copied().unwrap_or(0),
                dropped: d,
                warm_skip_not_applied,
                shared: kept.iter().any(|s| s.shared),
                clock_edges: kept.iter().map(|s| s.clock_edges).max().unwrap_or((0, 0)),
                start_up: most(kept.iter().map(|s| &s.start_up)),
                values,
            },
        );
    }
    let mut by_cat: BTreeMap<String, Vec<&TaskValue>> = BTreeMap::new();
    for t in out.tasks.values() {
        if let Some(c) = &t.category {
            by_cat.entry(c.clone()).or_default().push(t);
        }
    }
    for (c, ts) in by_cat {
        let mut m = BTreeMap::new();
        for metric in Metric::ALL {
            let mut sum = 0.0;
            let mut err = None;
            for t in &ts {
                match &t.values[&metric] {
                    Ok(v) => sum += v,
                    Err(e) => {
                        err = Some(format!("a task of the category: {e}"));
                        break;
                    }
                }
            }
            m.insert(
                metric,
                match err {
                    Some(e) => Err(e),
                    None => Ok(sum / as_f64(ts.len() as u64)),
                },
            );
        }
        out.categories.insert(c, m);
    }
    out
}

/// Mean, sample standard deviation and count.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Moments {
    /// Samples.
    pub n: u64,
    /// Mean.
    pub mean: f64,
    /// Sample standard deviation; `None` below two samples.
    pub sd: Option<f64>,
}

impl Moments {
    /// The moments of `v`; `None` when empty.
    #[must_use]
    pub fn of(v: &[f64]) -> Option<Moments> {
        if v.is_empty() {
            return None;
        }
        let n = as_f64(v.len() as u64);
        let mean = v.iter().sum::<f64>() / n;
        let sd = (v.len() >= 2)
            .then(|| (v.iter().map(|x| (x - mean) * (x - mean)).sum::<f64>() / (n - 1.0)).sqrt());
        Some(Moments {
            n: v.len() as u64,
            mean,
            sd,
        })
    }

    /// Coefficient of variation, %.
    #[must_use]
    pub fn cv_pct(&self) -> Option<f64> {
        let sd = self.sd?;
        (self.mean != 0.0).then(|| 100.0 * sd / self.mean)
    }

    /// As JSON (`mean`, `sd`, `n`, `cv_pct`).
    #[must_use]
    pub fn json(&self) -> Value {
        json!({ "mean": self.mean, "sd": self.sd, "n": self.n, "cv_pct": self.cv_pct() })
    }

    /// From [`Moments::json`].
    ///
    /// # Errors
    ///
    /// A missing `mean` or `n`.
    pub fn from_json(v: &Value) -> Result<Moments, String> {
        Ok(Moments {
            n: v.get("n")
                .and_then(Value::as_u64)
                .ok_or("moments without n")?,
            mean: v
                .get("mean")
                .and_then(Value::as_f64)
                .ok_or("moments without mean")?,
            sd: v.get("sd").and_then(Value::as_f64),
        })
    }
}

/// The statistics of one side across processes (luceneutil `stats`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Side {
    /// Mean, standard deviation and count.
    pub moments: Moments,
    /// Smallest value.
    pub min: f64,
    /// Largest value.
    pub max: f64,
}

impl Side {
    /// The statistics of `v`; `None` when empty.
    #[must_use]
    pub fn of(v: &[f64]) -> Option<Side> {
        Some(Side {
            moments: Moments::of(v)?,
            min: v.iter().copied().fold(f64::INFINITY, f64::min),
            max: v.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        })
    }
}

/// The significance test of two sides (luceneutil `benchUtil.py:1516-1572`,
/// with the Student *t* tail; rmp #273).
#[derive(Debug, Clone, PartialEq)]
pub struct Comparison {
    /// √((*s*b² + *s*c²) / 2), when tested.
    pub pooled_sd: Option<f64>,
    /// *t*, when tested (infinite when the pooled deviation is 0).
    pub t: Option<f64>,
    /// Degrees of freedom of *t*, 2*n* − 2, when tested.
    pub df: Option<u64>,
    /// *p*: the two-sided Student *t* tail of *t* at `df`; 1 when not
    /// tested, as luceneutil.
    pub p: f64,
    /// `Err(reason)` when no test is possible.
    pub tested: Result<(), String>,
    /// *p* ≤ 0.05.
    pub significant: bool,
    /// 100 · (*m*c − *m*b) / *m*b.
    pub pct: Option<f64>,
    /// The low end of the range.
    pub range_low: Option<f64>,
    /// The high end of the range.
    pub range_high: Option<f64>,
}

/// The significance level (luceneutil `benchUtil.py:1530`).
pub const ALPHA: f64 = 0.05;

/// The two-sided tail of Student's *t* distribution with `df` degrees of
/// freedom, P(|*T*| ≥ |*t*|) (rmp #273): 1 − *A*(*t* | ν) by the closed
/// forms for an integer ν of Abramowitz and Stegun, *Handbook of
/// Mathematical Functions* (1964, US government work), 26.7.3 (ν even)
/// and 26.7.4 (ν odd), with θ = arctan(*t* / √ν):
///
/// * ν even: *A* = sin θ (1 + ½ cos²θ + (1·3)/(2·4) cos⁴θ + … +
///   (1·3···(ν−3))/(2·4···(ν−2)) cos^(ν−2) θ);
/// * ν = 1: *A* = 2θ/π;
/// * ν odd > 1: *A* = (2/π)(θ + sin θ cos θ (1 + ⅔ cos²θ + … +
///   (2·4···(ν−3))/(3·5···(ν−2)) cos^(ν−3) θ)).
///
/// These are the regularised incomplete beta function
/// *I*_*x*(ν/2, ½), *x* = ν / (ν + *t*²), at integer ν, summed exactly;
/// the test's ν = 2*n* − 2 is always an integer. Derived from the
/// formulas, no code copied. `df` 0 or a NaN *t* gives 1.
#[must_use]
pub fn student_t_two_sided(t: f64, df: u64) -> f64 {
    if df == 0 || t.is_nan() {
        return 1.0;
    }
    if t.is_infinite() {
        return 0.0;
    }
    let t = t.abs();
    let nu = as_f64(df);
    let r = nu + t * t;
    let cos2 = nu / r;
    let sin = t / r.sqrt();
    let a = if df.is_multiple_of(2) {
        let (mut term, mut sum) = (1.0, 1.0);
        for k in 1..df / 2 {
            let k = as_f64(k);
            term *= (2.0 * k - 1.0) / (2.0 * k) * cos2;
            sum += term;
        }
        sin * sum
    } else {
        let theta = (t / nu.sqrt()).atan();
        if df == 1 {
            2.0 * theta / std::f64::consts::PI
        } else {
            let (mut term, mut sum) = (1.0, 1.0);
            for k in 1..df.div_ceil(2) - 1 {
                let k = as_f64(k);
                term *= (2.0 * k) / (2.0 * k + 1.0) * cos2;
                sum += term;
            }
            2.0 / std::f64::consts::PI * (theta + sin * cos2.sqrt() * sum)
        }
    };
    (1.0 - a).clamp(0.0, 1.0)
}

/// Compares baseline `b` with candidate `c` (module documentation).
#[must_use]
pub fn significance(b: &Moments, c: &Moments) -> Comparison {
    let sb = b.sd.unwrap_or(0.0);
    let sc = c.sd.unwrap_or(0.0);
    let (p, t, df, pooled_sd, tested) = if (sb != 0.0 || sc != 0.0) && b.n == c.n {
        let s = f64::sqrt((sb * sb + sc * sc) / 2.0);
        let t = if s != 0.0 && b.n != 0 {
            (c.mean - b.mean).abs() / (s * f64::sqrt(2.0 / as_f64(b.n)))
        } else {
            f64::INFINITY
        };
        let df = 2 * b.n - 2;
        (
            student_t_two_sided(t, df),
            Some(t),
            Some(df),
            Some(s),
            Ok(()),
        )
    } else {
        let reason = if b.n != c.n {
            format!("sample counts differ ({} vs {})", b.n, c.n)
        } else if b.n < 2 {
            "fewer than 2 samples per side".to_owned()
        } else {
            "both standard deviations are 0".to_owned()
        };
        (1.0, None, None, None, Err(reason))
    };
    let pct = (b.mean != 0.0).then(|| 100.0 * (c.mean - b.mean) / b.mean);
    let hi_b = b.mean + sb;
    let lo_b = b.mean - sb;
    Comparison {
        pooled_sd,
        t,
        df,
        p,
        significant: tested.is_ok() && p <= ALPHA,
        tested,
        pct,
        range_low: (hi_b != 0.0).then(|| 100.0 * ((c.mean - sc) - hi_b) / hi_b),
        range_high: (lo_b != 0.0).then(|| 100.0 * ((c.mean + sc) - lo_b) / lo_b),
    }
}

impl Comparison {
    /// The verdict text for `metric`: a significant increase of a cost is a
    /// regression, and so is a significant decrease of the throughput. Both
    /// directions are printed alike (Reporting honesty, rule 6).
    #[must_use]
    pub fn verdict(&self, metric: Metric) -> String {
        match &self.tested {
            Err(r) => format!("not tested: {r}"),
            Ok(()) if !self.significant => "no significant difference".to_owned(),
            Ok(()) => {
                let higher = self.pct.is_some_and(|p| p > 0.0);
                match (metric, higher) {
                    (Metric::Throughput, true) => "IMPROVEMENT (higher throughput)",
                    (Metric::Throughput, false) => "REGRESSION (lower throughput)",
                    (_, true) => "REGRESSION (higher cost)",
                    (_, false) => "IMPROVEMENT (lower cost)",
                }
                .to_owned()
            }
        }
    }

    /// The percentage difference and its range, or why it is unavailable.
    #[must_use]
    pub fn pct_text(&self) -> String {
        let f = |v: Option<f64>| v.map_or_else(|| "n/a".to_owned(), |x| format!("{x:+.1}%"));
        match self.pct {
            None => "n/a (baseline mean is 0)".to_owned(),
            Some(_) => format!(
                "{} ({} to {})",
                f(self.pct),
                f(self.range_low),
                f(self.range_high)
            ),
        }
    }

    /// The *p*-value text.
    #[must_use]
    pub fn p_text(&self) -> String {
        match self.tested {
            Ok(()) => format!("{:.3}", self.p),
            Err(_) => "-".to_owned(),
        }
    }

    /// As JSON.
    #[must_use]
    pub fn json(&self, metric: Metric) -> Value {
        json!({
            "pooled_sd": self.pooled_sd,
            "t": self.t.map(|t| if t.is_finite() { json!(t) } else { json!("inf") }),
            "df": self.df,
            "p": self.p,
            "p_method": "two-sided Student t, df = 2n - 2 (rmp #273)",
            "tested": self.tested.is_ok(),
            "not_tested_reason": self.tested.as_ref().err(),
            "significant": self.significant,
            "pct": self.pct,
            "range_low_pct": self.range_low,
            "range_high_pct": self.range_high,
            "verdict": self.verdict(metric),
        })
    }
}

/// The result checks of one process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckSet {
    /// `baseline` or `candidate`.
    pub side: String,
    /// The process iteration, from 1.
    pub iteration: usize,
    /// The checks, by key.
    pub checks: BTreeMap<String, String>,
    /// The checks of the process that are not compared
    /// ([`ProcessResults::unordered`]).
    pub unordered: usize,
}

/// What the result verification covered.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Verification {
    /// Processes compared.
    pub processes: usize,
    /// Keys whose value was compared in two processes or more.
    pub verified: usize,
    /// Keys not recorded by every process, with the number of processes
    /// that recorded them.
    pub partial: Vec<(String, usize)>,
    /// Checks not compared, over all processes: reads of data that several
    /// threads wrote at once (rmp #601).
    pub unordered: usize,
}

/// Verifies that every result key has one value across `sets` (luceneutil
/// `verifySame`).
///
/// # Errors
///
/// The first key with two values, naming the key (which names the task)
/// and both values with their competitor and iteration.
pub fn verify(sets: &[CheckSet]) -> Result<Verification, String> {
    let mut first: BTreeMap<&str, (&CheckSet, &str)> = BTreeMap::new();
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    for set in sets {
        for (k, v) in &set.checks {
            *seen.entry(k).or_default() += 1;
            match first.get(k.as_str()) {
                None => {
                    first.insert(k, (set, v));
                }
                Some((s0, v0)) if *v0 != v.as_str() => {
                    return Err(format!(
                        "result mismatch on {k}: {} iteration {}: {v0}; {} iteration {}: {v}. \
                         A wrong result voids the figures; no timing is reported",
                        s0.side, s0.iteration, set.side, set.iteration
                    ));
                }
                Some(_) => {}
            }
        }
    }
    Ok(Verification {
        processes: sets.len(),
        verified: seen.values().filter(|n| **n >= 2).count(),
        partial: seen
            .into_iter()
            .filter(|(_, n)| *n < sets.len())
            .map(|(k, n)| (k.to_owned(), n))
            .collect(),
        unordered: sets.iter().map(|s| s.unordered).sum(),
    })
}

/// What one competitor process's results say about its probes (rmp
/// #276): its calibration (TS-30 Measurement model, Probe overhead) and
/// the framework time between runs it measured (rmp #272).
#[derive(Debug, Clone, PartialEq)]
pub struct ProbeFloor {
    /// Median elapsed time of an empty probe interval, ns: inside every
    /// run's time.
    pub empty_interval_ns: Measure<u64>,
    /// Median process CPU an empty interval shows, µs.
    pub residual_cpu_us: Measure<i64>,
    /// The measured framework work per run outside its window: median
    /// elapsed ns, median CPU ns, runs (rmp #272, #284, #291).
    pub framework: Measure<(u64, u64, u64)>,
}

impl ProbeFloor {
    /// Reads the calibration of a results file's `run` line and the
    /// framework figures of its `end` line.
    #[must_use]
    pub fn of(header: &Value, end: &Value) -> ProbeFloor {
        let cal = &header["calibration"];
        let missing = |what: &str| format!("the results file has no calibration {what}");
        let fw = &end["framework_between_runs"];
        ProbeFloor {
            empty_interval_ns: cal["empty_interval_ns"]
                .as_u64()
                .ok_or_else(|| missing("empty_interval_ns")),
            residual_cpu_us: cal["residual"]["cpu_us"]
                .as_i64()
                .ok_or_else(|| missing("residual.cpu_us")),
            framework: match (
                fw["elapsed_ns"]["p50"].as_u64(),
                // rmp #284: `cpu_ns`; a file written before it holds
                // `cpu_us` (getrusage(RUSAGE_THREAD), in µs).
                fw["cpu_ns"]["p50"]
                    .as_u64()
                    .or_else(|| fw["cpu_us"]["p50"].as_u64().map(|us| us * 1000)),
                fw["runs"].as_u64(),
            ) {
                (Some(e), Some(c), Some(n)) => Ok((e, c, n)),
                _ => Err("the results file has no framework_between_runs (rmp #272)".to_owned()),
            },
        }
    }
}

/// Whether a side's value of `metric` may be compared under the probe
/// guards of its processes (rmp #276), as `run`'s report applies them
/// (`batch`: a run shorter than [`crate::probes::calibrate::BATCH_FACTOR`]
/// empty probe intervals; the attribution's CPU floor: CPU below 100 × the
/// residual CPU of an empty interval). The largest floor over the side's
/// processes applies. Only time and CPU have a guard.
///
/// # Errors
///
/// The reason the value is not tested, with its figures.
pub fn probe_guard(
    metric: Metric,
    mean: f64,
    side: &str,
    floors: &[ProbeFloor],
) -> Result<(), String> {
    let factor = crate::probes::calibrate::BATCH_FACTOR;
    match metric {
        Metric::Time => {
            let mut empty = 0;
            for f in floors {
                empty = empty.max(
                    f.empty_interval_ns
                        .clone()
                        .map_err(|e| format!("{side}: the probe guard cannot be checked: {e}"))?,
                );
            }
            let floor = as_f64(factor * empty);
            if mean < floor {
                return Err(format!(
                    "{side}: shorter than 100 empty probe intervals ({:.3} µs < 100 × {empty} ns, \
                     the calibration's empty interval): the probe is at least 1 % of it; batch \
                     it as {{ X > : N",
                    mean / 1e3
                ));
            }
            Ok(())
        }
        Metric::Cpu => {
            let mut residual = 0;
            for f in floors {
                residual = residual.max(
                    f.residual_cpu_us
                        .clone()
                        .map_err(|e| format!("{side}: the probe guard cannot be checked: {e}"))?,
                );
            }
            #[allow(clippy::cast_precision_loss)]
            let floor = (factor as i64 * residual) as f64;
            if residual > 0 && mean < floor {
                return Err(format!(
                    "{side}: CPU below 100 × the probe residual ({mean:.1} µs < 100 × {residual} \
                     µs of process CPU an empty probe interval shows): process CPU accounting \
                     (getrusage) cannot resolve it; batch it as {{ X > : N"
                ));
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// One competitor of a report.
#[derive(Debug, Clone)]
pub struct Competitor {
    /// `baseline` or `candidate`.
    pub name: String,
    /// The `--baseline` or `--candidate` argument.
    pub spec: String,
    /// The build: commit, binary path and SHA-256, as JSON.
    pub build: Value,
    /// The properties set for this competitor only.
    pub sets: Vec<(String, String)>,
    /// Its in-process selection parameters.
    pub params: InProcess,
    /// One summary per process iteration, in iteration order.
    pub summaries: Vec<ProcessSummary>,
    /// The noise warnings its processes printed (deduplicated).
    pub warnings: BTreeSet<String>,
    /// Whether a process ran on `tmpfs`.
    pub tmpfs: bool,
    /// The `lpg` commits its processes report (one, unless a build
    /// changed mid-run).
    pub commits: BTreeSet<String>,
    /// Each process's probe calibration, in iteration order (rmp #276).
    pub probes: Vec<ProbeFloor>,
}

/// One row of a report: a task or a category, one metric.
#[derive(Debug, Clone)]
pub struct Row {
    /// The task key, or `category <name>`.
    pub key: String,
    /// The metric.
    pub metric: Metric,
    /// The baseline across processes, or why it is unavailable.
    pub baseline: Result<Side, String>,
    /// The candidate across processes, or why it is unavailable.
    pub candidate: Result<Side, String>,
    /// The test, when both sides are available.
    pub comparison: Option<Comparison>,
    /// Whether a kept run's figures were shared with concurrent tasks.
    pub shared: bool,
    /// The window edges read with two clocks, and their measured CPU, ns,
    /// of the task's kept run with the most, baseline and candidate (rmp
    /// #304, #346); 0 for a category.
    pub clock_edges: [(u64, u64); 2],
    /// The start-up allocations (count, bytes) of the task's kept run with
    /// the most, baseline and candidate (rmp #333, #337), or why a kept
    /// run's are not known; 0 for a category.
    pub start_up: [Measure<(u64, u64)>; 2],
}

/// The largest of `xs` (count, then bytes), or the first reason one is not
/// known; (0, 0) for none.
fn most<'a>(xs: impl Iterator<Item = &'a Measure<(u64, u64)>>) -> Measure<(u64, u64)> {
    let mut m = (0, 0);
    for x in xs {
        m = m.max(x.clone()?);
    }
    Ok(m)
}

/// The start-up allocations of the kept run of task `key` with the most
/// over `summaries` (rmp #333, #337).
fn start_up_of(summaries: &[ProcessSummary], key: &str) -> Measure<(u64, u64)> {
    most(
        summaries
            .iter()
            .filter_map(|s| s.tasks.get(key))
            .map(|t| &t.start_up),
    )
}

/// The window edges read with two clocks, and their measured CPU, of
/// the kept run of task `key` with the most over `summaries` (rmp #304,
/// #346).
fn edges_of(summaries: &[ProcessSummary], key: &str) -> (u64, u64) {
    summaries
        .iter()
        .filter_map(|s| s.tasks.get(key))
        .map(|t| t.clock_edges)
        .max()
        .unwrap_or((0, 0))
}

fn across(
    summaries: &[ProcessSummary],
    key: &str,
    category: bool,
    metric: Metric,
) -> Result<(Vec<f64>, bool), String> {
    let mut v = Vec::with_capacity(summaries.len());
    let mut shared = false;
    for (i, s) in summaries.iter().enumerate() {
        let x = if category {
            s.categories
                .get(key)
                .ok_or_else(|| format!("absent from iteration {}", i + 1))?
                .get(&metric)
                .cloned()
                .unwrap_or_else(|| Err("no value".to_owned()))
        } else {
            let t = s
                .tasks
                .get(key)
                .ok_or_else(|| format!("absent from iteration {}", i + 1))?;
            shared |= t.shared;
            t.values
                .get(&metric)
                .cloned()
                .unwrap_or_else(|| Err("no value".to_owned()))
        };
        v.push(x.map_err(|e| format!("iteration {}: {e}", i + 1))?);
    }
    if v.is_empty() {
        return Err("no process iteration yet".to_owned());
    }
    Ok((v, shared))
}

/// The rows of a comparison: every category, then every task, each with
/// every metric; a comparison that fails a probe guard of either
/// competitor ([`probe_guard`]) is not tested, with the reason.
#[must_use]
pub fn rows(baseline_c: &Competitor, candidate_c: &Competitor) -> Vec<Row> {
    let (baseline, candidate) = (&baseline_c.summaries[..], &candidate_c.summaries[..]);
    let mut cats = BTreeSet::new();
    let mut tasks = BTreeSet::new();
    for s in baseline.iter().chain(candidate) {
        cats.extend(s.categories.keys().cloned());
        tasks.extend(s.tasks.keys().cloned());
    }
    let mut out = Vec::new();
    let keyed = cats
        .into_iter()
        .map(|c| (c, true))
        .chain(tasks.into_iter().map(|t| (t, false)));
    for (key, category) in keyed {
        for metric in Metric::ALL {
            let b = across(baseline, &key, category, metric);
            let c = across(candidate, &key, category, metric);
            let shared = b.as_ref().is_ok_and(|x| x.1) || c.as_ref().is_ok_and(|x| x.1);
            let side = |r: Result<(Vec<f64>, bool), String>| {
                r.and_then(|(v, _)| Side::of(&v).ok_or_else(|| "no value".to_owned()))
            };
            let (b, c) = (side(b), side(c));
            let comparison = match (&b, &c) {
                (Ok(b), Ok(c)) => {
                    let mut cmp = significance(&b.moments, &c.moments);
                    let guard =
                        probe_guard(metric, b.moments.mean, &baseline_c.name, &baseline_c.probes)
                            .and_then(|()| {
                                probe_guard(
                                    metric,
                                    c.moments.mean,
                                    &candidate_c.name,
                                    &candidate_c.probes,
                                )
                            });
                    if let Err(e) = guard {
                        cmp.tested = Err(e);
                        cmp.significant = false;
                        cmp.p = 1.0;
                        cmp.t = None;
                        cmp.df = None;
                        cmp.pooled_sd = None;
                    }
                    Some(cmp)
                }
                _ => None,
            };
            out.push(Row {
                key: if category {
                    format!("category {key}")
                } else {
                    key.clone()
                },
                metric,
                baseline: b,
                candidate: c,
                comparison,
                shared,
                clock_edges: if category {
                    [(0, 0), (0, 0)]
                } else {
                    [edges_of(baseline, &key), edges_of(candidate, &key)]
                },
                start_up: if category {
                    [Ok((0, 0)), Ok((0, 0))]
                } else {
                    [start_up_of(baseline, &key), start_up_of(candidate, &key)]
                },
            });
        }
    }
    out
}

/// A side's cell: mean ± sd (cv, n), in the metric's unit.
fn cell(metric: Metric, s: &Result<Side, String>) -> String {
    match s {
        Err(e) => format!("n/a: {e}"),
        Ok(s) => {
            let m = s.moments;
            let sd =
                m.sd.map_or_else(|| "n/a".to_owned(), |sd| metric.format(sd));
            let cv = m
                .cv_pct()
                .map_or_else(|| "cv n/a".to_owned(), |c| format!("cv {c:.1}%"));
            format!("{} ± {sd} ({cv}, n={})", metric.format(m.mean), m.n)
        }
    }
}

/// Everything a report shows.
#[derive(Debug, Clone)]
pub struct Report {
    /// The comparison id (its results directory name).
    pub id: String,
    /// The algorithm file.
    pub alg: String,
    /// Process iterations done.
    pub done: usize,
    /// Process iterations planned.
    pub iterations: usize,
    /// The static seed (task selection), fixed for the run.
    pub static_seed: String,
    /// Per iteration: its seed and its competitor order.
    pub seeds: Vec<(String, Vec<String>)>,
    /// Whether `EvictOsCache` ran before each process iteration.
    pub cold: bool,
    /// The properties set for both competitors.
    pub sets: Vec<(String, String)>,
    /// Baseline and candidate.
    pub competitors: [Competitor; 2],
    /// The result verification.
    pub verification: Verification,
}

impl Report {
    fn rows(&self) -> Vec<Row> {
        rows(&self.competitors[0], &self.competitors[1])
    }

    fn table(&self, rows: &[Row]) -> Vec<[String; 8]> {
        let tmpfs = self.competitors.iter().any(|c| c.tmpfs);
        rows.iter()
            .map(|r| {
                let mut notes = Vec::new();
                if r.shared {
                    notes.push("shared with concurrent tasks".to_owned());
                }
                if tmpfs && r.metric.io() {
                    notes.push("tmpfs: not representative".to_owned());
                }
                // rmp #304: framework CPU in no section, in the CPU figure.
                if r.metric == Metric::Cpu && r.clock_edges.iter().any(|e| e.0 > 0) {
                    for (c, (n, ns)) in self.competitors.iter().zip(r.clock_edges) {
                        notes.push(format!(
                            "{}: {} per run, framework CPU, not subtracted",
                            c.name,
                            crate::report::clock_edges_note(n, ns),
                        ));
                    }
                }
                // rmp #337: std's start-up of framework threads, in the
                // allocation figures (rmp #333).
                if matches!(r.metric, Metric::Allocations | Metric::HeapBytes) {
                    let sides = [&r.baseline, &r.candidate];
                    for ((c, side), su) in self.competitors.iter().zip(sides).zip(&r.start_up) {
                        match (side, su) {
                            (Ok(_), Ok((n, b))) if *n > 0 => notes.push(format!(
                                "{}: {} in the kept run with the most, in the figure, not \
                                 subtracted",
                                c.name,
                                crate::report::start_up_text(*n, *b),
                            )),
                            (Ok(_), Err(e)) => {
                                notes.push(format!("{}: threadStartUp n/a ({e})", c.name));
                            }
                            _ => {}
                        }
                    }
                }
                let (pct, p, verdict) = match &r.comparison {
                    Some(c) => (c.pct_text(), c.p_text(), c.verdict(r.metric)),
                    None => (
                        "-".into(),
                        "-".into(),
                        "not compared: a side is unavailable".into(),
                    ),
                };
                [
                    r.key.clone(),
                    format!("{} [{}]", r.metric.name(), r.metric.unit()),
                    cell(r.metric, &r.baseline),
                    cell(r.metric, &r.candidate),
                    pct,
                    p,
                    verdict,
                    notes.join("; "),
                ]
            })
            .collect()
    }

    fn header_lines(&self) -> Vec<String> {
        let mut l = vec![
            format!("comparison {} of {}", self.id, self.alg),
            format!(
                "process iterations: {} of {}; static seed {}; cold: {}",
                self.done, self.iterations, self.static_seed, self.cold
            ),
        ];
        for (i, (seed, order)) in self.seeds.iter().enumerate() {
            l.push(format!(
                "iteration {}: seed {seed}, order {}",
                i + 1,
                order.join(", ")
            ));
        }
        if !self.sets.is_empty() {
            l.push(format!("properties of both: {}", sets_text(&self.sets)));
        }
        for c in &self.competitors {
            let p = c.params;
            #[allow(clippy::cast_precision_loss)]
            let warmup = p.warmup_ns as f64 / 1e9;
            l.push(format!(
                "{}: {} commit(s) {}; build {}; properties {}; warmup.sec {warmup}, warm.skip {}, slow.skip.pct {}",
                c.name,
                c.spec,
                c.commits.iter().cloned().collect::<Vec<_>>().join(", "),
                c.build,
                if c.sets.is_empty() { "-".to_owned() } else { sets_text(&c.sets) },
                p.warm_skip,
                p.slow_skip_pct
            ));
            l.push(probe_line(c));
            for w in &c.warnings {
                l.push(format!("NOISE ({}): {w}", c.name));
            }
            if c.tmpfs {
                l.push(format!(
                    "{}: work directory on tmpfs: I/O and durability figures are not representative",
                    c.name
                ));
            }
        }
        // rmp #294: what the CPU figures hold of the metrics sink.
        l.push(crate::report::METRICS_SINK_CPU.to_owned());
        let v = &self.verification;
        if v.verified == 0 && v.partial.is_empty() {
            l.push(
                "result verification: no task recorded a result check (checksum, row count or \
                 digest); the results were not verified"
                    .to_owned(),
            );
        } else {
            l.push(format!(
                "result verification: {} result(s) equal across {} processes",
                v.verified, v.processes
            ));
            for (k, n) in &v.partial {
                l.push(format!(
                    "WARNING: result {k} recorded by {n} of {} processes only",
                    v.processes
                ));
            }
        }
        if v.unordered > 0 {
            l.push(format!(
                "result verification: {} read check(s) of all processes NOT compared across \
                 processes: several threads wrote the data they read, in an order that differs \
                 from process to process; each was checked within its process only",
                v.unordered
            ));
        }
        l
    }

    fn significant_lines(rows: &[Row]) -> Vec<String> {
        let mut l = Vec::new();
        for r in rows {
            if let Some(c) = &r.comparison
                && c.significant
            {
                l.push(format!(
                    "{}: {} {} {} (p {})",
                    c.verdict(r.metric),
                    r.key,
                    r.metric.name(),
                    c.pct_text(),
                    c.p_text()
                ));
            }
        }
        l
    }

    fn drop_lines(&self) -> Vec<String> {
        let mut l = Vec::new();
        for c in &self.competitors {
            let mut per: BTreeMap<&str, (u64, u64, u64, Dropped, u64)> = BTreeMap::new();
            for s in &c.summaries {
                for (k, t) in &s.tasks {
                    let e = per.entry(k).or_default();
                    e.0 += t.runs;
                    e.1 += t.kept;
                    e.2 += t.failed;
                    e.3.add(&t.dropped);
                    e.4 += u64::from(t.warm_skip_not_applied);
                }
            }
            for (k, (runs, kept, failed, d, nws)) in per {
                let mut s = format!(
                    "{}: {k}: {runs} completed runs, {kept} kept, {} dropped (warmup {}, winddown {}, warm.skip {}, slow.skip.pct {}), {failed} failed/refused/timed out",
                    c.name,
                    d.total(),
                    d.warmup,
                    d.winddown,
                    d.warm_skip,
                    d.slow_skip
                );
                if nws > 0 {
                    let _ = write!(
                        s,
                        "; warm.skip not applied in {nws} process(es): no more than warm.skip runs"
                    );
                }
                l.push(s);
            }
            let mut fails: BTreeMap<&Failure, usize> = BTreeMap::new();
            for s in &c.summaries {
                for f in &s.failures {
                    *fails.entry(f).or_default() += 1;
                }
            }
            for (f, n) in fails {
                l.push(format!(
                    "{}: {} {} x{n}: {}",
                    c.name, f.task, f.outcome, f.message
                ));
            }
        }
        l
    }

    /// The text report.
    #[must_use]
    pub fn text(&self) -> String {
        let rows = self.rows();
        let mut out = String::new();
        for l in self.header_lines() {
            out.push_str(&l);
            out.push('\n');
        }
        out.push_str("\nSignificant changes (p <= 0.05; regressions and improvements alike):\n");
        let sig = Report::significant_lines(&rows);
        if sig.is_empty() {
            out.push_str("  none\n");
        }
        for l in sig {
            let _ = writeln!(out, "  {l}");
        }
        let head = [
            "Task",
            "Metric",
            "Baseline",
            "Candidate",
            "Pct diff (range)",
            "p",
            "Verdict",
            "Notes",
        ];
        let table = self.table(&rows);
        let mut w = head.map(str::len);
        for r in &table {
            for (i, c) in r.iter().enumerate() {
                w[i] = w[i].max(c.chars().count());
            }
        }
        out.push('\n');
        let line = |cells: &[String]| {
            let mut s = String::new();
            for (i, c) in cells.iter().enumerate() {
                let _ = write!(s, "{c:<width$}  ", width = w[i]);
            }
            s.trim_end().to_owned()
        };
        out.push_str(&line(&head.map(str::to_owned)));
        out.push('\n');
        for r in &table {
            out.push_str(&line(r));
            out.push('\n');
        }
        out.push_str("\nRuns per task (summed over process iterations):\n");
        for l in self.drop_lines() {
            let _ = writeln!(out, "  {l}");
        }
        out
    }

    /// The Markdown report.
    #[must_use]
    pub fn markdown(&self) -> String {
        let esc = |s: &str| s.replace('|', "\\|");
        let rows = self.rows();
        let mut out = format!("# Comparison `{}`\n\n", self.id);
        for l in self.header_lines() {
            let _ = writeln!(out, "* {}", esc(&l));
        }
        out.push_str("\n## Significant changes (p ≤ 0.05)\n\n");
        let sig = Report::significant_lines(&rows);
        if sig.is_empty() {
            out.push_str("None.\n");
        }
        for l in sig {
            let _ = writeln!(out, "* {}", esc(&l));
        }
        out.push_str(
            "\n## Results\n\n| Task | Metric | Baseline | Candidate | Pct diff (range) | p | Verdict | Notes |\n|---|---|---|---|---|---|---|---|\n",
        );
        for r in self.table(&rows) {
            let cells: Vec<String> = r.iter().map(|c| esc(c)).collect();
            let _ = writeln!(out, "| {} |", cells.join(" | "));
        }
        out.push_str("\n## Runs per task\n\n");
        for l in self.drop_lines() {
            let _ = writeln!(out, "* {}", esc(&l));
        }
        out
    }

    /// The JSON report.
    #[must_use]
    pub fn json(&self) -> Value {
        let side = |s: &Result<Side, String>| match s {
            Ok(s) => json!({ "mean": s.moments.mean, "sd": s.moments.sd, "n": s.moments.n,
                "cv_pct": s.moments.cv_pct(), "min": s.min, "max": s.max }),
            Err(e) => json!({ "unavailable": e }),
        };
        let tmpfs = self.competitors.iter().any(|c| c.tmpfs);
        let rows: Vec<Value> = self
            .rows()
            .iter()
            .map(|r| {
                json!({
                    "key": r.key, "metric": r.metric.name(), "baseline": side(&r.baseline),
                    "candidate": side(&r.candidate),
                    "comparison": r.comparison.as_ref().map(|c| c.json(r.metric)),
                    "shared": r.shared,
                    "clock_edges": r.clock_edges,
                    "start_up": r.start_up.iter().map(|s| match s {
                        Ok((n, b)) => json!({ "count": n, "bytes": b }),
                        Err(e) => json!({ "unavailable": e }),
                    }).collect::<Vec<_>>(),
                    "tmpfs_not_representative": tmpfs && r.metric.io(),
                })
            })
            .collect();
        let comp = |c: &Competitor| {
            json!({
                "name": c.name, "spec": c.spec, "build": c.build,
                "sets": c.sets.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>(),
                "warmup_ns": c.params.warmup_ns, "warm_skip": c.params.warm_skip,
                "slow_skip_pct": c.params.slow_skip_pct,
                "warnings": c.warnings, "tmpfs": c.tmpfs, "commits": c.commits,
                "probe_overhead": probe_line(c),
                "drops_and_failures": self.drop_lines().into_iter()
                    .filter(|l| l.starts_with(&format!("{}:", c.name))).collect::<Vec<_>>(),
            })
        };
        json!({
            "type": "comparison",
            "id": self.id,
            "alg": self.alg,
            "iterations_done": self.done,
            "iterations": self.iterations,
            "static_seed": self.static_seed,
            "seeds": self.seeds.iter().map(|(s, o)| json!({ "seed": s, "order": o })).collect::<Vec<_>>(),
            "cold": self.cold,
            "sets": self.sets.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>(),
            "competitors": [comp(&self.competitors[0]), comp(&self.competitors[1])],
            "verification": {
                "processes": self.verification.processes,
                "verified": self.verification.verified,
                "partial": self.verification.partial.iter()
                    .map(|(k, n)| json!({ "key": k, "processes": n })).collect::<Vec<_>>(),
                "unordered": self.verification.unordered,
            },
            "alpha": ALPHA,
            "rows": rows,
        })
    }
}

/// The probe residual line of a competitor (rmp #276): the calibration's
/// empty interval and residual CPU over its processes, the framework time
/// between runs it measured (rmp #272), and the guards they set.
fn probe_line(c: &Competitor) -> String {
    fn range<T: Copy + Ord + std::fmt::Display>(v: &[Measure<T>]) -> String {
        let ok: Vec<T> = v.iter().filter_map(|x| x.as_ref().ok().copied()).collect();
        match (ok.iter().min(), ok.iter().max()) {
            (Some(a), Some(b)) if ok.len() == v.len() && a == b => format!("{a}"),
            (Some(a), Some(b)) if ok.len() == v.len() => format!("{a}-{b}"),
            _ => v
                .iter()
                .find_map(|x| x.as_ref().err())
                .map_or_else(|| "n/a: no process yet".to_owned(), |e| format!("n/a: {e}")),
        }
    }
    let empty: Vec<Measure<u64>> = c
        .probes
        .iter()
        .map(|p| p.empty_interval_ns.clone())
        .collect();
    let cpu: Vec<Measure<i64>> = c.probes.iter().map(|p| p.residual_cpu_us.clone()).collect();
    let fw_e: Vec<Measure<u64>> = c
        .probes
        .iter()
        .map(|p| p.framework.clone().map(|f| f.0))
        .collect();
    let fw_c: Vec<Measure<u64>> = c
        .probes
        .iter()
        .map(|p| p.framework.clone().map(|f| f.1))
        .collect();
    format!(
        "{}: probe overhead inside each run (calibration medians, range over {} processes): \
         empty interval {} ns, residual CPU {} µs; framework between runs (measured, rmp #272): \
         median {} ns elapsed, {} ns CPU per run (the process's CPU in serial sections, rmp \
         #291); not tested: times shorter than 100 empty intervals and CPU below \
         100 × the residual (rmp #276)",
        c.name,
        c.probes.len(),
        range(&empty),
        range(&cpu),
        range(&fw_e),
        range(&fw_c),
    )
}

/// `k=v, k=v`.
#[must_use]
pub fn sets_text(sets: &[(String, String)]) -> String {
    sets.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Why a comparison's profiles come from extra processes (rmp #317,
/// DECISION on that task), stated with every profile section.
pub const PROFILE_NOTE: &str = "one extra profiled process per competitor after the measured \
     iterations, on one seed for both; kept out of every figure, p-value and verdict above and out \
     of the history: the profilers slow a run 3.6-11.7x (rmp #307 DECISION 2760), so their runs \
     are not compared. luceneutil profiles its measured processes (benchUtil.py:1022 @ 0617f58)";

/// One competitor's profile of `compare --profile cpu|heap` (rmp #317).
#[derive(Debug, Clone)]
pub struct SideProfile {
    /// `baseline` or `candidate`.
    pub name: String,
    /// The profiled process's results directory.
    pub dir: String,
    /// The profiled process's log (the profiler's own messages).
    pub log: String,
    /// Its `hotspots.json` ([`crate::attrib::hot::post_process`]), or why
    /// it is unavailable.
    pub hotspots: Result<Value, String>,
    /// lpg-bench's warnings in the profiled process's log (a build
    /// without frame pointers).
    pub warnings: Vec<String>,
}

/// The profiles of both competitors (rmp #317), printed after the
/// comparison's figures, the top functions (cpu) or allocation sites
/// (heap) of each named task side by side.
#[derive(Debug, Clone)]
pub struct ProfileReport {
    /// `cpu` or `heap`.
    pub profiler: String,
    /// The seed of the profiled processes.
    pub seed: String,
    /// How the profile treats inlined functions: the CPU profiles'
    /// `inline_frames` ([`crate::profile::INLINE_NOTE`]) or
    /// [`crate::profile::HEAP_INLINE_NOTE`].
    pub inline_note: String,
    /// Baseline and candidate.
    pub sides: [SideProfile; 2],
}

/// One task of one competitor's profile: its totals line and its ranked
/// lists, each `(label, entries)` with `(percent or bytes text, name)`.
struct TaskProfile {
    total: String,
    lists: Vec<(&'static str, Vec<(String, String)>)>,
    json: Value,
}

impl ProfileReport {
    fn heap(&self) -> bool {
        self.profiler == "heap"
    }

    /// The task profiles of `side`, by task name.
    fn tasks(&self, side: &SideProfile) -> BTreeMap<String, TaskProfile> {
        let Ok(h) = &side.hotspots else {
            return BTreeMap::new();
        };
        let pairs = |v: &Value| -> Vec<(String, u64)> {
            v.as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|p| Some((p.get(0)?.as_str()?.to_owned(), p.get(1)?.as_u64()?)))
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut out = BTreeMap::new();
        for t in h["tasks"].as_array().into_iter().flatten() {
            let Some(name) = t["task"].as_str() else {
                continue;
            };
            let tp = if self.heap() {
                let (n, b) = (
                    t["allocations"].as_u64().unwrap_or(0),
                    t["bytes"].as_u64().unwrap_or(0),
                );
                let (fn_, fb) = (
                    t["framework_allocations"].as_u64().unwrap_or(0),
                    t["framework_bytes"].as_u64().unwrap_or(0),
                );
                // rmp #332: the allocations outside Rust's global
                // allocator, as `run --profile heap` prints them (rmp
                // #328); a profile from before rmp #328 has none.
                let outside = match (
                    t["outside_allocations"].as_u64(),
                    t["outside_bytes"].as_u64(),
                ) {
                    (Some(on), Some(ob)) => {
                        format!("{on} allocations, {ob} B")
                    }
                    _ => "n/a (the profile's hotspots.json holds no outside totals)".to_owned(),
                };
                let by_bytes = pairs(&t["by_bytes"]);
                let by_count = pairs(&t["by_count"]);
                TaskProfile {
                    total: format!(
                        "{n} allocations, {b} B (framework's, apart: {fn_} allocations, {fb} B; \
                         outside Rust's global allocator (libc's own), apart: {outside})"
                    ),
                    lists: vec![
                        (
                            "bytes",
                            by_bytes
                                .iter()
                                .map(|(s, v)| (format!("{v} B"), s.clone()))
                                .collect(),
                        ),
                        (
                            "count",
                            by_count
                                .iter()
                                .map(|(s, v)| (format!("{v}"), s.clone()))
                                .collect(),
                        ),
                    ],
                    json: json!({ "allocations": n, "bytes": b, "framework_allocations": fn_,
                        "framework_bytes": fb,
                        "outside_allocations": t["outside_allocations"].as_u64(),
                        "outside_bytes": t["outside_bytes"].as_u64(),
                        "by_bytes": by_bytes, "by_count": by_count,
                        "inline_frames": self.inline_note }),
                }
            } else {
                let samples = t["samples"].as_u64().unwrap_or(0);
                #[allow(clippy::cast_precision_loss)]
                let pct = |c: u64| format!("{:.1} %", 100.0 * c as f64 / samples.max(1) as f64);
                let selfs = pairs(&t["self"]);
                let incl = pairs(&t["inclusive"]);
                TaskProfile {
                    total: format!("{samples} samples"),
                    lists: vec![
                        (
                            "self",
                            selfs.iter().map(|(f, c)| (pct(*c), f.clone())).collect(),
                        ),
                        (
                            "inclusive",
                            incl.iter().map(|(f, c)| (pct(*c), f.clone())).collect(),
                        ),
                    ],
                    json: json!({ "samples": samples, "self": selfs, "inclusive": incl,
                        "inline_frames": self.inline_note }),
                }
            };
            out.insert(name.to_owned(), tp);
        }
        out
    }

    /// Every task name of either side.
    fn names(per: &[BTreeMap<String, TaskProfile>; 2]) -> BTreeSet<String> {
        per.iter().flat_map(|m| m.keys().cloned()).collect()
    }

    /// The text of a side that has no profile of `task`.
    fn absent(&self, side: &SideProfile) -> String {
        match &side.hotspots {
            Err(e) => format!("unavailable: {e}"),
            Ok(_) if self.heap() => "no allocation in this task's runs".to_owned(),
            Ok(_) => "no sample in this task's runs".to_owned(),
        }
    }

    fn header_lines(&self) -> Vec<String> {
        let what = if self.heap() {
            format!(
                "heaptrack: top {} allocation sites per task by bytes and by count; the \
                 framework's allocations totalled apart (rmp #309)",
                crate::attrib::hot::TOP_N
            )
        } else {
            format!(
                "perf record --call-graph fp: top {} functions per task by self and inclusive \
                 samples; process-wide: a sample of overlapping runs counts in each",
                crate::attrib::hot::TOP_N
            )
        };
        let mut l = vec![
            format!("{PROFILE_NOTE}; seed {}", self.seed),
            what,
            format!("inlined functions: {}", self.inline_note),
        ];
        for s in &self.sides {
            l.push(match &s.hotspots {
                Ok(_) => format!("{}: profiled process {}, log {}", s.name, s.dir, s.log),
                Err(e) => format!("{}: profile unavailable: {e} (log {})", s.name, s.log),
            });
            for w in &s.warnings {
                l.push(format!("{}: {w}", s.name));
            }
        }
        l
    }

    /// The text section, appended to `compare.txt`.
    #[must_use]
    pub fn text(&self) -> String {
        let per = [self.tasks(&self.sides[0]), self.tasks(&self.sides[1])];
        let mut out = format!(
            "\n------------> Profiles per competitor (compare --profile {})\n",
            self.profiler
        );
        for l in self.header_lines() {
            let _ = writeln!(out, "  {l}");
        }
        for task in Self::names(&per) {
            let [b, c] = [per[0].get(&task), per[1].get(&task)];
            let total = |t: Option<&TaskProfile>, s: &SideProfile| {
                t.map_or_else(|| self.absent(s), |t| t.total.clone())
            };
            let _ = writeln!(
                out,
                "\n  Task {task}: {} {}; {} {}",
                self.sides[0].name,
                total(b, &self.sides[0]),
                self.sides[1].name,
                total(c, &self.sides[1])
            );
            let labels: Vec<&str> = b
                .or(c)
                .map(|t| t.lists.iter().map(|l| l.0).collect())
                .unwrap_or_default();
            for (li, label) in labels.iter().enumerate() {
                let list = |t: Option<&TaskProfile>| -> Vec<String> {
                    t.and_then(|t| t.lists.get(li))
                        .map(|l| l.1.iter().map(|(v, n)| format!("{v:>14}  {n}")).collect())
                        .unwrap_or_default()
                };
                let (lb, lc) = (list(b), list(c));
                let w = lb
                    .iter()
                    .map(|s| s.chars().count())
                    .max()
                    .unwrap_or(0)
                    .max(self.sides[0].name.len());
                let _ = writeln!(
                    out,
                    "    {label:<9} {:<3} {:<w$} | {}",
                    "#", self.sides[0].name, self.sides[1].name
                );
                for i in 0..lb.len().max(lc.len()) {
                    let _ = writeln!(
                        out,
                        "    {:<9} {:<3} {:<w$} | {}",
                        "",
                        i + 1,
                        lb.get(i).map_or("", String::as_str),
                        lc.get(i).map_or("", String::as_str)
                    );
                }
            }
        }
        out
    }

    /// The Markdown section, appended to `compare.md`.
    #[must_use]
    pub fn markdown(&self) -> String {
        let esc = |s: &str| s.replace('|', "\\|");
        let per = [self.tasks(&self.sides[0]), self.tasks(&self.sides[1])];
        let mut out = format!(
            "\n## Profiles per competitor (`--profile {}`)\n\n",
            self.profiler
        );
        for l in self.header_lines() {
            let _ = writeln!(out, "* {}", esc(&l));
        }
        for task in Self::names(&per) {
            let [b, c] = [per[0].get(&task), per[1].get(&task)];
            let total = |t: Option<&TaskProfile>, s: &SideProfile| {
                t.map_or_else(|| self.absent(s), |t| t.total.clone())
            };
            let _ = writeln!(
                out,
                "\n### Task `{}`\n\n* {}: {}\n* {}: {}",
                esc(&task),
                self.sides[0].name,
                esc(&total(b, &self.sides[0])),
                self.sides[1].name,
                esc(&total(c, &self.sides[1]))
            );
            let labels: Vec<&str> = b
                .or(c)
                .map(|t| t.lists.iter().map(|l| l.0).collect())
                .unwrap_or_default();
            for (li, label) in labels.iter().enumerate() {
                let list = |t: Option<&TaskProfile>| -> Vec<(String, String)> {
                    t.and_then(|t| t.lists.get(li))
                        .map(|l| l.1.clone())
                        .unwrap_or_default()
                };
                let (lb, lc) = (list(b), list(c));
                let _ = writeln!(
                    out,
                    "\n| # | {b} {label} | {b} | {c} {label} | {c} |\n|---|---|---|---|---|",
                    b = self.sides[0].name,
                    c = self.sides[1].name
                );
                for i in 0..lb.len().max(lc.len()) {
                    let cell = |l: &[(String, String)]| {
                        l.get(i).map_or_else(
                            || (String::new(), String::new()),
                            |(v, n)| (v.clone(), format!("`{}`", n.replace('`', "'"))),
                        )
                    };
                    let ((vb, nb), (vc, nc)) = (cell(&lb), cell(&lc));
                    let _ = writeln!(
                        out,
                        "| {} | {} | {} | {} | {} |",
                        i + 1,
                        vb,
                        esc(&nb),
                        vc,
                        esc(&nc)
                    );
                }
            }
        }
        out
    }

    /// The JSON section, the `profile` member of `compare.json`.
    #[must_use]
    pub fn json(&self) -> Value {
        let per = [self.tasks(&self.sides[0]), self.tasks(&self.sides[1])];
        let side_json = |i: usize, task: &str| match per[i].get(task) {
            Some(t) => t.json.clone(),
            None => json!({ "unavailable": self.absent(&self.sides[i]),
                "inline_frames": self.inline_note }),
        };
        let tasks: Vec<Value> = Self::names(&per)
            .iter()
            .map(|t| {
                json!({ "task": t, self.sides[0].name.clone(): side_json(0, t),
                    self.sides[1].name.clone(): side_json(1, t) })
            })
            .collect();
        json!({
            "profiler": self.profiler,
            "seed": self.seed,
            "note": PROFILE_NOTE,
            "inline_frames": self.inline_note,
            "top_n": crate::attrib::hot::TOP_N,
            "competitors": self.sides.iter().map(|s| json!({
                "name": s.name, "dir": s.dir, "log": s.log, "warnings": s.warnings,
                "unavailable": s.hotspots.as_ref().err(),
            })).collect::<Vec<_>>(),
            "tasks": tasks,
        })
    }
}
