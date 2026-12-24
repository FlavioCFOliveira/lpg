//! The report tasks (TS-30 Benchmark framework, Reports; rmp #116):
//! `RepAll`, `RepSumByName`, `RepSumByNameRound`, `RepSelectByPref`,
//! `RepSumByPref`, `RepSumByPrefRound`.
//!
//! Ported from Apache Lucene `lucene/benchmark/src/java/org/apache/lucene/
//! benchmark/byTask/tasks/ReportTask.java`, `RepAllTask.java`,
//! `RepSumByNameTask.java`, `RepSumByNameRoundTask.java`,
//! `RepSelectByPrefTask.java`, `RepSumByPrefTask.java` and
//! `RepSumByPrefRoundTask.java` @ `3d903e3` (Apache-2.0, Copyright The
//! Apache Software Foundation): the selection (ended runs; by name prefix),
//! the grouping (by name; by round and name, `round.name`) in order of
//! first appearance, the aggregation by `TaskStats.add`, Lucene's columns
//! (Operation, round, by-round columns, runCnt, recsPerRun, rec/s,
//! elapsedSec) and its alternate-line marking. Report tasks record no
//! statistics.
//!
//! Additions required by the spec (Reports; Reporting honesty):
//!
//! * each row's per-run elapsed mean with its standard deviation, *n* and
//!   coefficient of variation;
//! * the resource columns, each header with its unit; a figure its source
//!   cannot give is printed `n/a` with its reason below the table;
//! * the failed, refused and timed-out runs: counted per row and listed
//!   one by one (a group with only failures still has its row);
//! * notes: `shared` (process-wide figures shared with concurrent tasks),
//!   `batch` (shorter than 100 empty probe intervals: batch as
//!   `{ X > : N`), `allocProbe>1%` (the counting allocator's overhead,
//!   the `allocProbe` column, above 1 % of the elapsed time; rmp #129),
//!   `multiplexed` (hardware counters not on the PMU the whole
//!   time);
//! * the noise warnings, the probe overhead and, on `tmpfs`, the "tmpfs:
//!   not representative" mark of the I/O and durability columns;
//! * the latency distribution of every named task of the report
//!   (HdrHistogram, 3 significant digits): p50, p90, p99, p99.9, max of
//!   the service time, and of the response time from the scheduled start
//!   for a child of a rate-paced sequence.

use std::borrow::Borrow as _;
use std::collections::BTreeMap;

use crate::probes::alloc::FREES_UNAVAILABLE;
use crate::probes::metrics::{MetricDelta, MetricKind};
use crate::probes::{Measure, SHARED_OVERLAP};
use crate::run::PerfRunData;
use crate::stats::{Distribution, Latency, Levels, Outcome, TaskStats};
use crate::task::{PerfTask, Registry, TaskCtx, TaskError, TaskSpec, no_params};

/// The six report kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `RepAll`: every ended run.
    All,
    /// `RepSumByName`: runs summed by name.
    SumByName,
    /// `RepSumByNameRound`: runs summed by round and name.
    SumByNameRound,
    /// `RepSelectByPref`: every ended run whose name has the prefix.
    SelectByPref,
    /// `RepSumByPref`: runs with the prefix, summed by name.
    SumByPref,
    /// `RepSumByPrefRound`: runs with the prefix, summed by round and name.
    SumByPrefRound,
}

impl Kind {
    /// The command name.
    #[must_use]
    pub fn command(self) -> &'static str {
        match self {
            Kind::All => "RepAll",
            Kind::SumByName => "RepSumByName",
            Kind::SumByNameRound => "RepSumByNameRound",
            Kind::SelectByPref => "RepSelectByPref",
            Kind::SumByPref => "RepSumByPref",
            Kind::SumByPrefRound => "RepSumByPrefRound",
        }
    }

    fn title(self, prefix: Option<&str>) -> String {
        let p = prefix.unwrap_or("");
        match self {
            Kind::All => "Report All".to_owned(),
            Kind::SumByName => "Report Sum By (any) Name".to_owned(),
            Kind::SumByNameRound => "Report Sum By (any) Name and Round".to_owned(),
            Kind::SelectByPref => format!("Report Select By Prefix ({p})"),
            Kind::SumByPref => format!("Report Sum By Prefix ({p})"),
            Kind::SumByPrefRound => format!("Report sum by Prefix ({p}) and Round"),
        }
    }

    fn prefixed(self) -> bool {
        matches!(
            self,
            Kind::SelectByPref | Kind::SumByPref | Kind::SumByPrefRound
        )
    }

    fn sums(self) -> bool {
        !matches!(self, Kind::All | Kind::SelectByPref)
    }

    fn by_round(self) -> bool {
        matches!(self, Kind::SumByNameRound | Kind::SumByPrefRound)
    }
}

/// One row: the aggregate of the completed runs of a group, and its
/// failed runs.
#[derive(Debug, Clone)]
pub struct Row {
    /// The task name.
    pub name: String,
    /// The aggregate of the completed runs; `None` when every run failed.
    pub stats: Option<TaskStats>,
    /// The level readings of the completed runs (rmp #280); `None` when
    /// every run failed.
    pub levels: Option<Levels>,
    /// The round of the group (`None`: several rounds).
    pub round: Option<usize>,
    /// The failed, refused and timed-out runs: run number, round, outcome.
    pub failures: Vec<(u64, Option<usize>, Outcome)>,
}

/// A computed report.
#[derive(Debug, Clone)]
pub struct Report {
    /// The kind.
    pub kind: Kind,
    /// The prefix of a prefix report.
    pub prefix: Option<String>,
    /// The rows in order of first appearance.
    pub rows: Vec<Row>,
    /// Runs the selection matched (Lucene `reported`).
    pub reported: usize,
    /// Runs in the points (Lucene `outOf`).
    pub out_of: usize,
}

/// Selects, groups and aggregates `stats` (in start order) as `kind`
/// does, in one pass: a slice, or the records read from the spool. Pure:
/// the report tests call it on known statistics.
#[must_use]
pub fn compute<I>(kind: Kind, prefix: Option<&str>, stats: I) -> Report
where
    I: IntoIterator,
    I::Item: std::borrow::Borrow<TaskStats>,
{
    let mut rows: Vec<Row> = Vec::new();
    let mut index: BTreeMap<String, usize> = BTreeMap::new();
    let mut reported = 0;
    let mut out_of = 0;
    for item in stats {
        let s: &TaskStats = item.borrow();
        out_of += 1;
        if kind.prefixed() && !s.name.starts_with(prefix.unwrap_or("")) {
            continue;
        }
        reported += 1;
        let key = if kind.by_round() {
            format!(
                "{}.{}",
                s.round.map_or_else(|| "-1".to_owned(), |r| r.to_string()),
                s.name
            )
        } else {
            s.name.clone()
        };
        let row_ix = if kind.sums() {
            match index.get(&key) {
                Some(&i) => i,
                None => {
                    rows.push(Row {
                        name: s.name.clone(),
                        stats: None,
                        levels: None,
                        round: s.round,
                        failures: Vec::new(),
                    });
                    index.insert(key, rows.len() - 1);
                    rows.len() - 1
                }
            }
        } else {
            rows.push(Row {
                name: s.name.clone(),
                stats: None,
                levels: None,
                round: s.round,
                failures: Vec::new(),
            });
            rows.len() - 1
        };
        let row = &mut rows[row_ix];
        if row.round != s.round {
            row.round = None;
        }
        if s.outcome == Outcome::Ok {
            match &mut row.stats {
                Some(a) => a.add(s),
                None => row.stats = Some(s.clone()),
            }
            match &mut row.levels {
                Some(l) => l.add(&Levels::of(s)),
                None => row.levels = Some(Levels::of(s)),
            }
        } else {
            row.failures.push((s.run_num, s.round, s.outcome.clone()));
        }
    }
    Report {
        kind,
        prefix: prefix.map(str::to_owned),
        rows,
        reported,
        out_of,
    }
}

/// A row's aggregate and level readings, as a cell reads them; it
/// dereferences to the aggregate.
pub struct Agg<'a> {
    /// The aggregate of the completed runs.
    pub stats: &'a TaskStats,
    /// Their level readings (rmp #280).
    pub levels: &'a Levels,
}

impl std::ops::Deref for Agg<'_> {
    type Target = TaskStats;
    fn deref(&self) -> &TaskStats {
        self.stats
    }
}

/// The text of a column's cell for a row, or why it is unavailable.
type Cell = Box<dyn Fn(&Agg<'_>) -> Measure<String>>;

/// The header and the cell of one column for a row.
struct Col {
    header: String,
    io: bool,
    cell: Cell,
}

#[allow(clippy::cast_precision_loss)]
fn f2(x: f64) -> String {
    format!("{x:.2}")
}

fn avg(total: u64, runs: u64) -> u64 {
    total / runs.max(1)
}

/// Why a metric column of a name lpg never emitted is unavailable (rmp
/// #274; before, the cell printed `0`).
pub const METRIC_NEVER_EMITTED: &str = "lpg emitted no metric of this name in this process (no counter update, no \
     gauge, no histogram sample inside a measured interval): the cell is not a 0";

/// What the process-wide I/O figures hold of the framework's own I/O (rmp
/// #314): the run report's legend and the `--trace io` table state it.
pub const PROCESS_IO_NOTE: &str = "process I/O (rchar, syscr, wchar, syscw, read_bytes, \
     write_bytes of /proc/self/io, the cache rule's rchar, and the --trace io system-call table) \
     is the whole process's: it includes the framework's own reads of /proc (status, io, task \
     stat) and of the hardware counters, counted by the probes and shown beside rchar as the \
     probes' reads and bytes, its reads of the record spool (report tasks such as \
     RepSumByName read the spooled run records inside their own window and inside every \
     window that encloses them, rmp #327), and its writes of the record spool, the results \
     file and /proc/self/clear_refs, which are not counted apart; nothing is subtracted (rmp \
     #314); \
     lpg's own storage I/O is st.read_bytes[B] and st.write_bytes[B]";

/// What the CPU figures hold of the framework's metrics sink (rmp #294,
/// rmp #290 FINDING 2598): lpg calls the sink on its own threads, inside
/// the measured windows, whenever it updates a metric. The cost cannot be
/// measured per run without timing every call, which would change it, so
/// it is stated and never estimated or subtracted (rmp #290 DECISION
/// 2602). The run report's legend and `compare`'s header print it.
pub const METRICS_SINK_CPU: &str = "CPU figures (user[ms], sys[ms], cpu_us) include the framework's metrics sink, \
     which lpg's threads call inside the measured windows whenever lpg updates a metric (one \
     lock-free lookup and one relaxed atomic per update, rmp #266): it is not measured per run, \
     so no figure is given and none is subtracted (rmp #294)";

/// A hardware counter's cell (rmp #274): the raw count over the time the
/// counter was on the PMU, with the share of its enabled time it ran when
/// the kernel multiplexed it (the count is then partial, and is not
/// scaled: rmp #115).
///
/// # Errors
///
/// The counter never ran, or was never enabled, in the interval.
pub fn hw_cell(v: &crate::probes::hw::HwValue) -> Measure<String> {
    if v.enabled_ns == 0 {
        return Err("the counter was not enabled in the interval".to_owned());
    }
    if v.running_ns == 0 {
        return Err(
            "the kernel multiplexed the counter out of the PMU for the whole interval".to_owned(),
        );
    }
    if v.running_ns >= v.enabled_ns {
        Ok(v.count.to_string())
    } else {
        #[allow(clippy::cast_precision_loss)]
        let pct = 100.0 * v.running_ns as f64 / v.enabled_ns as f64;
        Ok(format!("{} ({pct:.1}% on PMU)", v.count))
    }
}

/// The metric columns of `name` (rmp #274), by the kind lpg emitted it
/// as: a counter's increase `[Δ]`; a gauge's value at the end `[end]`; a
/// histogram's sample count `[samples]` and its p50 and p99 (HdrHistogram
/// buckets at 3 significant digits; the exact value when the delta
/// determines it, `HistDelta::exact_value`, rmp #288); one column
/// unavailable with [`METRIC_NEVER_EMITTED`] for a
/// name lpg never emitted.
fn metric_columns(name: &str, kind: Option<MetricKind>) -> Vec<Col> {
    fn get<'a>(s: &'a TaskStats, name: &str) -> Result<Option<&'a MetricDelta>, String> {
        if s.resources.overlap {
            return Err(SHARED_OVERLAP.to_owned());
        }
        Ok(s.resources.metrics.get(name))
    }
    let n = name.to_owned();
    match kind {
        None => vec![Col {
            header: format!("{name}[n/a]"),
            io: false,
            cell: Box::new(|_| Err(METRIC_NEVER_EMITTED.to_owned())),
        }],
        Some(MetricKind::Counter) => vec![Col {
            header: format!("{name}[Δ]"),
            io: false,
            cell: Box::new(move |s| match get(s, &n)? {
                Some(MetricDelta::Counter(c)) => Ok(c.to_string()),
                // A counter lpg updates is not in a delta when it did not
                // move in the runs: its increase is 0.
                None => Ok("0".to_owned()),
                Some(_) => Err(format!("{n} is not a counter in these runs")),
            }),
        }],
        Some(MetricKind::Gauge) => vec![Col {
            header: format!("{name}[end]"),
            io: false,
            cell: Box::new(move |s| match get(s, &n)? {
                Some(MetricDelta::Gauge(g)) => Ok(g.to_string()),
                None => Err("lpg had not set this gauge by the end of these runs".to_owned()),
                Some(_) => Err(format!("{n} is not a gauge in these runs")),
            }),
        }],
        Some(MetricKind::Histogram) => {
            fn hist<'a>(
                s: &'a TaskStats,
                n: &str,
            ) -> Result<Option<&'a crate::probes::metrics::HistDelta>, String> {
                match get(s, n)? {
                    Some(MetricDelta::Histogram(h)) => Ok(Some(h)),
                    None => Ok(None),
                    Some(_) => Err(format!("{n} is not a histogram in these runs")),
                }
            }
            let q = move |quantile: f64, n: String| -> Cell {
                // rmp #288: the exact value when the delta determines it.
                Box::new(move |s| match hist(s, &n)? {
                    Some(h) if h.count > 0 => Ok(h.quantile(quantile).to_string()),
                    _ => Err("lpg recorded no sample of this histogram in these runs".to_owned()),
                })
            };
            vec![
                Col {
                    header: format!("{name}[samples]"),
                    io: false,
                    cell: Box::new(move |s| Ok(hist(s, &n)?.map_or(0, |h| h.count).to_string())),
                },
                Col {
                    header: format!("{name}[p50]"),
                    io: false,
                    cell: q(0.5, name.to_owned()),
                },
                Col {
                    header: format!("{name}[p99]"),
                    io: false,
                    cell: q(0.99, name.to_owned()),
                },
            ]
        }
    }
}

fn columns(
    metrics: &[(String, Option<MetricKind>)],
    hw_on: bool,
    ovh: Result<crate::probes::calibrate::AllocOverhead, String>,
) -> Vec<Col> {
    let mut c: Vec<Col> = vec![
        Col {
            header: "runCnt".into(),
            io: false,
            cell: Box::new(|s| Ok(s.num_runs.to_string())),
        },
        Col {
            header: "recsPerRun".into(),
            io: false,
            cell: Box::new(|s| Ok(avg(s.records, s.num_runs).to_string())),
        },
        Col {
            header: "rec/s".into(),
            io: false,
            #[allow(clippy::cast_precision_loss)]
            cell: Box::new(|s| Ok(f2(s.records as f64 * 1e9 / s.elapsed_ns.max(1) as f64))),
        },
        Col {
            header: "elapsedSec[s]".into(),
            io: false,
            #[allow(clippy::cast_precision_loss)]
            cell: Box::new(|s| Ok(format!("{:.3}", s.elapsed_ns as f64 / 1e9))),
        },
        Col {
            header: "mean[ms]".into(),
            io: false,
            cell: Box::new(|s| Ok(format!("{:.3}", s.elapsed.mean / 1e6))),
        },
        Col {
            header: "sd[ms]".into(),
            io: false,
            cell: Box::new(|s| {
                s.elapsed
                    .sd()
                    .map(|v| format!("{:.3}", v / 1e6))
                    .ok_or_else(|| "a standard deviation needs n ≥ 2".to_owned())
            }),
        },
        Col {
            header: "cv[%]".into(),
            io: false,
            cell: Box::new(|s| {
                s.elapsed.cv_pct().map(f2).ok_or_else(|| {
                    "a coefficient of variation needs n ≥ 2 and a non-zero mean".to_owned()
                })
            }),
        },
        Col {
            header: "n".into(),
            io: false,
            cell: Box::new(|s| Ok(s.elapsed.n.to_string())),
        },
        Col {
            header: "user[ms]".into(),
            io: false,
            #[allow(clippy::cast_precision_loss)]
            cell: Box::new(|s| {
                s.resources
                    .cpu
                    .clone()
                    .map(|c| format!("{:.3}", c.user_us as f64 / 1e3))
            }),
        },
        Col {
            header: "sys[ms]".into(),
            io: false,
            #[allow(clippy::cast_precision_loss)]
            cell: Box::new(|s| {
                s.resources
                    .cpu
                    .clone()
                    .map(|c| format!("{:.3}", c.sys_us as f64 / 1e3))
            }),
        },
        Col {
            header: "majflt[#]".into(),
            io: false,
            cell: Box::new(|s| s.resources.cpu.clone().map(|c| c.majflt.to_string())),
        },
        Col {
            header: "vcsw[#]".into(),
            io: false,
            cell: Box::new(|s| s.resources.cpu.clone().map(|c| c.nvcsw.to_string())),
        },
        Col {
            header: "alloc[B]".into(),
            io: false,
            cell: Box::new(|s| s.resources.alloc.clone().map(|a| a.bytes.to_string())),
        },
        Col {
            header: "allocs[#]".into(),
            io: false,
            cell: Box::new(|s| s.resources.alloc.clone().map(|a| a.count.to_string())),
        },
        Col {
            // The time the counting allocator added to the elapsed time
            // (rmp #122 DECISION), beside the figures it inflates.
            header: "allocProbe[ms]".into(),
            io: false,
            cell: Box::new(move |s| {
                let o = ovh.clone()?;
                let a = s.resources.alloc.clone()?;
                Ok(format!("{:.3}", o.of(a.count, s.shared) / 1e6))
            }),
        },
        Col {
            header: "freed[B]".into(),
            io: false,
            cell: Box::new(|s| s.resources.alloc.clone().map(|a| a.freed_bytes.to_string())),
        },
        Col {
            header: "frees[#]".into(),
            io: false,
            cell: Box::new(|_| Err(FREES_UNAVAILABLE.to_owned())),
        },
        Col {
            // The framework's allocations inside the window (rmp #246):
            // none for a task run, its children's set-up, tear-down,
            // hooks, probes and statistics for a sequence.
            header: "fwkAlloc[B]".into(),
            io: false,
            cell: Box::new(|s| {
                s.resources
                    .alloc
                    .clone()
                    .map(|a| a.framework_bytes.to_string())
            }),
        },
        Col {
            // rmp #275: the live heap at the start, and the peak above it.
            header: "avgHeapStart[B]".into(),
            io: false,
            // rmp #280: a level, averaged also over shared runs.
            cell: Box::new(|s| s.levels.mean(&s.levels.heap_start).map(|v| v.to_string())),
        },
        Col {
            header: "avgPeakUp[B]".into(),
            io: false,
            // rmp #275: below the allocator's counting resolution the
            // peak is unavailable, never 0.
            cell: Box::new(|s| match &s.resources.alloc {
                Ok(a) => a
                    .peak_above_start_measured()
                    .map(|p| avg(p, s.num_runs).to_string()),
                Err(e) => Err(e.clone()),
            }),
        },
        Col {
            header: "avgRSS[KiB]".into(),
            io: false,
            cell: Box::new(|s| s.levels.mean(&s.levels.rss).map(|v| v.to_string())),
        },
        Col {
            header: "avgRSSStart[KiB]".into(),
            io: false,
            cell: Box::new(|s| s.levels.mean(&s.levels.rss_start).map(|v| v.to_string())),
        },
        Col {
            header: "avgHWMUp[KiB]".into(),
            io: false,
            cell: Box::new(|s| {
                crate::probes::procfs::peak_per_interval()
                    .map_err(|e| format!("VmHWM is the process's peak, not the run's: {e}"))?;
                s.resources
                    .memory
                    .clone()
                    .map(|m| avg(m.peak_above_start_kib(), s.num_runs).to_string())
            }),
        },
        Col {
            // rmp #272: the framework's own sections inside the window.
            header: "fwk[ms]".into(),
            io: false,
            #[allow(clippy::cast_precision_loss)]
            cell: Box::new(|s| {
                s.resources
                    .framework
                    .clone()
                    .map(|f| format!("{:.3}", f.elapsed_ns as f64 / 1e6))
            }),
        },
        Col {
            header: "fwkCPU[ms]".into(),
            io: false,
            #[allow(clippy::cast_precision_loss)]
            cell: Box::new(|s| {
                s.resources
                    .framework
                    .clone()
                    .map(|f| format!("{:.3}", f.cpu_ns as f64 / 1e6))
            }),
        },
        // rmp #270: the bytes lpg read and wrote through its `Storage`,
        // counted exactly by the counting wrapper; `/proc/self/io`
        // `write_bytes` charges whole page-cache folios (rmp #259 FINDING
        // FD11) and stays in the results file only, under `io`.
        Col {
            header: "st.read_bytes[B]".into(),
            io: true,
            cell: Box::new(|s| {
                s.resources
                    .storage
                    .clone()
                    .map(|c| c.read_bytes().to_string())
            }),
        },
        Col {
            header: "st.write_bytes[B]".into(),
            io: true,
            cell: Box::new(|s| {
                s.resources
                    .storage
                    .clone()
                    .map(|c| c.write_bytes().to_string())
            }),
        },
        Col {
            header: "st.ops[#]".into(),
            io: true,
            cell: Box::new(|s| {
                s.resources
                    .storage
                    .clone()
                    .map(|c| c.operations().to_string())
            }),
        },
        Col {
            header: "st.syncs[#]".into(),
            io: true,
            cell: Box::new(|s| s.resources.storage.clone().map(|c| c.syncs().to_string())),
        },
        Col {
            header: "avgSpace[B]".into(),
            io: true,
            cell: Box::new(|s| {
                s.resources
                    .space
                    .clone()
                    .map(|v| avg(v, s.num_runs).to_string())
            }),
        },
    ];
    if hw_on {
        // rmp #274: user space only (`exclude_kernel`, rmp #115), so the
        // headers carry perf's `:u` modifier.
        for (i, (name, _)) in crate::probes::hw::EVENTS.iter().enumerate() {
            c.push(Col {
                header: format!("{name}:u[#]"),
                io: false,
                cell: Box::new(move |s| {
                    s.resources
                        .hw
                        .as_ref()
                        .map_err(Clone::clone)
                        .and_then(|h| hw_cell(&h.values[i]))
                }),
            });
        }
    }
    for (m, kind) in metrics {
        c.extend(metric_columns(m, *kind));
    }
    c
}

/// Whether the counting allocator's overhead on the runs of `s` (its
/// allocation count times the calibrated cost per allocation, the
/// `allocProbe` column) exceeds 1 % of their elapsed time: the probe
/// overhead rule of rmp #129 (TS-30 Measurement model, Probe overhead).
/// The `batch` note covers the timer probe; batching does not lower this
/// share, which grows with the allocations per run, so the row is flagged.
#[must_use]
pub fn alloc_probe_above_1pct(
    s: &TaskStats,
    ovh: &Result<crate::probes::calibrate::AllocOverhead, String>,
) -> bool {
    let (Ok(o), Ok(a)) = (ovh, &s.resources.alloc) else {
        return false;
    };
    #[allow(clippy::cast_precision_loss)]
    let elapsed = s.elapsed_ns as f64;
    elapsed > 0.0 && o.of(a.count, s.shared) > 0.01 * elapsed
}

/// The note of a row whose window holds window edges read with two
/// clocks (rmp #304): their count and their framework CPU in no section,
/// measured on the thread that read both clocks (rmp #346,
/// [`crate::probes::FrameworkWork::clock_edge_ns`]); shown, never
/// subtracted.
#[must_use]
pub fn clock_edges_note(edges: u64, ns: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let us = ns as f64 / 1e3;
    format!("in no section: {edges} clock edges, {us:.1} µs (measured)")
}

/// The note of a row whose window holds framework threads joined in a
/// section of the joining thread's clock (rmp #311, #312): their count,
/// and the upper bound of the CPU of the `bounded` exits that readings of
/// the process's clock bracket (rmp #346,
/// [`crate::probes::FrameworkWork::thread_exit_bound_ns`]); the others are
/// counted, not measured. Shown, never subtracted.
#[must_use]
pub fn thread_exits_note(exits: u64, bounded: u64, bound_ns: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let us = bound_ns as f64 / 1e3;
    match bounded {
        0 => format!("{exits} thread exits not measured"),
        b if b >= exits => {
            format!("in no section: {exits} thread exits ≤ {us:.1} µs (upper bound)")
        }
        b => format!(
            "in no section: {b} of {exits} thread exits ≤ {us:.1} µs (upper bound), {} not measured",
            exits - b
        ),
    }
}

/// The note of a row whose measured allocations hold std's start-up of
/// framework threads (rmp #333): their count and bytes, in alloc[B] and
/// allocs[#]; shown, never subtracted.
#[must_use]
pub fn start_up_note(count: u64, bytes: u64) -> String {
    format!("{} in allocs[#] and alloc[B]", start_up_text(count, bytes))
}

/// The disclosure of std's start-up allocations of framework threads held
/// in an allocation figure (rmp #333), shared by the report's notes, the
/// attribution panel's heap line and `compare.txt` (rmp #337).
#[must_use]
pub fn start_up_text(count: u64, bytes: u64) -> String {
    format!("threadStartUp: {count} allocations, {bytes} B")
}

/// The note of a row whose start-up allocations are not known (rmp #337,
/// [`crate::probes::alloc::START_UP_UNRESOLVED`]).
pub const START_UP_NA_NOTE: &str = "threadStartUp n/a";

fn notes(
    s: Option<&TaskStats>,
    failed: usize,
    ovh: &Result<crate::probes::calibrate::AllocOverhead, String>,
) -> String {
    let mut n = Vec::new();
    if let Some(s) = s {
        if s.shared {
            n.push("shared".to_owned());
        }
        if s.needs_batching {
            n.push("batch".to_owned());
        }
        if alloc_probe_above_1pct(s, ovh) {
            n.push("allocProbe>1%".to_owned());
        }
        if s.resources
            .hw
            .as_ref()
            .is_ok_and(crate::probes::hw::HwDelta::multiplexed)
        {
            n.push("multiplexed".to_owned());
        }
        if s.resources
            .framework
            .as_ref()
            .is_ok_and(|f| f.concurrent_sections > 0)
        {
            n.push("fwkConcurrent".to_owned());
        }
        if let Ok(f) = &s.resources.framework
            && f.clock_edges > 0
        {
            n.push(clock_edges_note(f.clock_edges, f.clock_edge_ns));
        }
        if let Ok(f) = &s.resources.framework
            && f.thread_exits > 0
        {
            n.push(thread_exits_note(
                f.thread_exits,
                f.thread_exits_bounded,
                f.thread_exit_bound_ns,
            ));
        }
        if let Ok(a) = &s.resources.alloc {
            match a.start_up() {
                Ok((c, b)) if c > 0 => n.push(start_up_note(c, b)),
                Ok(_) => {}
                Err(_) => n.push(START_UP_NA_NOTE.to_owned()),
            }
        }
    }
    if failed > 0 {
        n.push(format!("failed {failed}"));
    }
    n.join(",")
}

fn latency_line(name: &str, l: &Latency) -> Vec<String> {
    let q = |h: &Distribution| {
        // rmp #327: one precision (ns) for every figure of the line, so
        // that no printed percentile exceeds the printed maximum.
        let us = |v: u64| {
            #[allow(clippy::cast_precision_loss)]
            let x = v as f64 / 1e3;
            format!("{x:.3}")
        };
        let b = h.buckets();
        // One sample: every percentile is that sample, known exactly
        // (rmp #274), not its bucket's top; otherwise the bucket value
        // within the exact minimum and maximum (rmp #292,
        // `Distribution::percentile`).
        let pq = |q: f64| {
            if h.len() == 1 {
                us(h.max())
            } else {
                us(b.value_at_quantile(q).clamp(h.min(), h.max()))
            }
        };
        format!(
            "n={} p50={} p90={} p99={} p99.9={} max={}",
            h.len(),
            pq(0.5),
            pq(0.9),
            pq(0.99),
            pq(0.999),
            // Exact to the nanosecond (rmp #274).
            us(h.max())
        )
    };
    let mut out = vec![format!("  {name} service time [µs]: {}", q(&l.service))];
    if !l.response.is_empty() {
        out.push(format!(
            "  {name} response time from the scheduled start [µs]: {}",
            q(&l.response)
        ));
    }
    out
}

/// The label of a profiled run's figures (`--profile`, the child's
/// `LPG_BENCH_PROFILED`; rmp #307, #309), or `None` for a plain run. Pure.
///
/// Under heaptrack the heap peaks are heaptrack's process's: the same
/// lowering of concurrent writers' peaks was measured with the framework's
/// markers and without them (rmp #309 TEST), so it is the profiler's
/// effect on lpg's interleaving, which no framework change can undo.
#[must_use]
pub fn profiled_note(profiled: Option<&str>) -> Option<String> {
    let tool = match profiled? {
        "Heap" => "heaptrack (--profile heap)",
        "Cpu" => "perf record (--profile cpu)",
        "Io" => "strace (--trace io)",
        other => other,
    };
    let heap = if profiled == Some("Heap") {
        " heaptrack intercepts every allocation and serialises them, which slows the run and \
         changes how lpg's threads interleave: the heap peaks (avgPeakUp[B], avgHWMUp[KiB]) are \
         those of the profiled process, not lpg's unprofiled peaks (concurrent writers' peaks \
         were significantly lower under heaptrack with the framework's markers and without \
         them alike, rmp #309);"
    } else {
        ""
    };
    Some(format!(
        "PROFILED RUN: every figure was measured under {tool}, which changes the process's \
         timing;{heap} compare it only with runs profiled the same way (history keeps it out \
         of comparisons, rmp #307)"
    ))
}

/// The report as text.
#[must_use]
pub fn render(r: &Report, run: &PerfRunData) -> String {
    let cfg = run.config();
    let metrics: Vec<String> = cfg
        .get_str("report.metrics")
        .map(|m| {
            m.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let agg = run.probes().metrics();
    let metrics: Vec<(String, Option<MetricKind>)> = metrics
        .into_iter()
        .map(|m| {
            let k = agg.kind_of(&m);
            (m, k)
        })
        .collect();
    let hw = run.probes().hw_status();
    let tmpfs = run.environment().tmpfs();
    let ovh = run.calibration().alloc_overhead.clone();
    let mut cols = columns(&metrics, hw.is_ok(), ovh.clone());
    // The cache verdict (rmp #192): its rule and figures are in the cache
    // diagnosis at the end of the run.
    match crate::cache::Thresholds::from_config(&cfg) {
        Ok(t) => cols.push(Col {
            header: "cache".into(),
            io: true,
            cell: Box::new(move |s| {
                if s.resources.overlap {
                    return Err(SHARED_OVERLAP.to_owned());
                }
                crate::cache::diagnose_stats(s, &t)
                    .verdict
                    .map(|v| v.name().to_owned())
            }),
        }),
        Err(e) => cols.push(Col {
            header: "cache".into(),
            io: true,
            cell: Box::new(move |_| Err(e.clone())),
        }),
    }
    let round_cols = cfg.round_columns();
    let mut header: Vec<String> = vec!["Operation".into(), "round".into()];
    header.extend(round_cols.iter().map(|c| (*c).to_owned()));
    header.extend(cols.iter().map(|c| {
        if c.io && tmpfs {
            format!("{}*", c.header)
        } else {
            c.header.clone()
        }
    }));
    header.push("notes".into());
    // Every distinct reason of each column, with the rows it applies to.
    let mut unavailable: BTreeMap<String, Vec<(String, Vec<String>)>> = BTreeMap::new();
    let mut table: Vec<Vec<String>> = Vec::new();
    for row in &r.rows {
        let mut line = vec![
            row.name.clone(),
            row.round.map_or_else(|| "-".to_owned(), |x| x.to_string()),
        ];
        line.extend(cfg.round_values(row.round));
        for c in &cols {
            match (&row.stats, &row.levels) {
                (Some(stats), Some(levels)) => match (c.cell)(&Agg { stats, levels }) {
                    Ok(v) => line.push(v),
                    Err(e) => {
                        let reasons = unavailable.entry(c.header.clone()).or_default();
                        match reasons.iter_mut().find(|(r, _)| *r == e) {
                            Some((_, rows)) => rows.push(row.name.clone()),
                            None => reasons.push((e, vec![row.name.clone()])),
                        }
                        line.push("n/a".into());
                    }
                },
                _ => line.push("-".into()),
            }
        }
        line.push(notes(row.stats.as_ref(), row.failures.len(), &ovh));
        table.push(line);
    }
    let widths: Vec<usize> = (0..header.len())
        .map(|i| {
            table
                .iter()
                .map(|l| l[i].chars().count())
                .chain(std::iter::once(header[i].chars().count()))
                .max()
                .unwrap_or(0)
        })
        .collect();
    let fmt = |l: &[String]| {
        l.iter()
            .enumerate()
            .map(|(i, v)| {
                if i == 0 {
                    format!("{v:<w$}", w = widths[i])
                } else {
                    format!("{v:>w$}", w = widths[i])
                }
            })
            .collect::<Vec<_>>()
            .join("   ")
    };
    let mut out = String::new();
    let title = r.kind.title(r.prefix.as_deref());
    if r.kind.sums() {
        out.push_str(&format!(
            "\n------------> {title} ({} about {} out of {})\n",
            r.rows.len(),
            r.reported,
            r.out_of
        ));
    } else {
        out.push_str(&format!(
            "\n------------> {title} ({} out of {})\n",
            r.reported, r.out_of
        ));
    }
    for w in run.environment().warnings() {
        out.push_str(&format!("NOISE: {w}\n"));
    }
    let c = run.calibration();
    out.push_str(&format!(
        "probe overhead inside each run: {} ns elapsed, {} µs CPU, {} allocations ({} B), rchar {} B, syscr {}, hardware counters {} (calibration medians)\n",
        c.empty_interval_ns,
        c.residual_cpu_us,
        c.residual_allocs,
        c.residual_alloc_bytes,
        c.residual_rchar,
        c.residual_syscr,
        c.hw_residual_text()
    ));
    out.push_str(&c.alloc_overhead_text());
    out.push('\n');
    out.push_str(&run.framework_runs().text());
    out.push('\n');
    out.push_str(&run.framework_runs().edge_gap_text());
    out.push('\n');
    if r.reported == 0 {
        out.push_str("No Matching Entries Were Found!\n");
        return out;
    }
    out.push_str(&fmt(&header));
    out.push('\n');
    for (i, l) in table.iter().enumerate() {
        let mut line = fmt(l);
        // Lucene marks every second line when there are more than two
        // (`ReportTask.genPartialReport`).
        if table.len() > 2 && (i + 1) % 2 == 0 {
            line = line.replace("   ", " - ");
        }
        out.push_str(&line);
        out.push('\n');
        if let Some(b) = r.rows[i]
            .stats
            .as_ref()
            .and_then(|s| s.counts_by_time.as_ref())
            && let Some(end) = b.counts.iter().rposition(|&c| c != 0)
        {
            // Lucene prints the slots before the last non-zero one.
            let slots: Vec<String> = b.counts[..end].iter().map(u64::to_string).collect();
            out.push_str(&format!(
                "  by time ({} ms slots): {}\n",
                b.step_ms,
                slots.join(" ")
            ));
        }
    }
    if tmpfs {
        out.push_str(
            "* I/O and durability columns: tmpfs: not representative (the work directory is on \
             tmpfs)\n",
        );
    }
    if let Err(e) = &hw {
        out.push_str(&format!("hardware counters: unavailable: {e}\n"));
    }
    for (col, reasons) in &unavailable {
        if let [(why, _)] = reasons.as_slice() {
            out.push_str(&format!("n/a in {col}: {why}\n"));
            continue;
        }
        for (why, rows) in reasons {
            let mut names = rows.clone();
            names.dedup();
            out.push_str(&format!("n/a in {col} ({}): {why}\n", names.join(", ")));
        }
    }
    if hw.is_ok() {
        out.push_str(&format!(
            "hardware counters: user space only (perf_event_attr.exclude_kernel = 1; perf's :u \
             modifier): kernel cycles and instructions are not counted; a count marked (x% on \
             PMU) ran that share of its enabled time and is the raw, unscaled count; each run's \
             counts hold the probes' own work between the two counter readings, whose \
             instructions do not depend on the threads alive (its cycles do vary: median 0.7 to \
             4.2 % more with 15 threads and a database open than with 2 threads, over six rounds \
             on an AMD Ryzen 9 5900HX, cause not established): {} per run (calibration on empty intervals, so a \
             task's own execution, however short, is not in it), shown, never subtracted (rmp \
             #326, #348)\n",
            run.calibration().hw_residual_text()
        ));
    }
    out.push_str(
        "notes: shared = process-wide figures shared with concurrent tasks, their set-up and \
         tear-down included (a row aggregating \
         several runs that include a shared one shows its process-wide deltas n/a, rmp #271, and keeps its levels avgHeapStart, avgRSS and avgRSSStart, averaged per run, rmp #280); batch = shorter than \
         100 empty probe intervals, batch as { X > : N; allocProbe>1% = the counting allocator \
         added more than 1 % to the elapsed time (allocProbe column; alloc.count=false times \
         without it); multiplexed = hardware counters not on the PMU the whole time; \
         fwkConcurrent = a framework section inside the window (a task's set-up or tear-down, \
         the release of a sequence's tasks) ran while measured code could run on another thread \
         (parallel or background tasks): the lpg work it started on lpg's threads is counted as \
         measured code in alloc[B], allocs[#], user[ms] and sys[ms], and its fwkCPU[ms] is the \
         framework thread's CPU only (rmp #291); in no section: N clock edges, X µs \
         (measured) = the window holds N edges read with two clocks (a window read with the \
         thread clock of a clone of a parallel block of several threads or of a background \
         task, and getrusage; a section of one clock followed by one of the other), whose CPU \
         is in no section: X = their CPU, each measured on the thread that read both clocks as \
         its clock's reading after the other clock's reading less its reading before it (so \
         each holds part of one clock read), counted in user[ms] and sys[ms] and in no \
         fwkCPU[ms], shown and never subtracted (rmp #304, #346); in no section: N thread \
         exits ≤ X µs (upper bound) = the window holds N framework threads (background tasks' \
         threads, clones of parallel blocks started by a clone or by a thread running beside \
         background tasks) joined in a section of the joining thread's own clock, whose exits \
         after their last reading run on a clock that ends with them: X = the process's CPU \
         between readings that bracket the exits (the last clone's end and the block's window \
         end, less the joining section and the clones' exit tails; a background thread's last \
         reading and the end of its join, once it has left /proc), so an upper bound that also \
         holds any other CPU of that interval; in no section: K of N thread exits ≤ X µs \
         (upper bound), M not measured, or N thread exits not measured = M exits that no such \
         readings bracket (a background \
         thread that ended before its join, while other sections and windows ran, possibly of \
         the process's clock; a block with no window), counted in user[ms] and sys[ms] and in \
         no fwkCPU[ms]; all shown and never subtracted (rmp #311, #312, #346); each such \
         thread's CPU after its last section until its last reading (its \
         wake-up and readings) is measured with its own clock and is in fwkCPU[ms] \
         (exit_tail_ns in the results, rmp #318); threadStartUp: N allocations, B B = std's \
         allocations starting framework threads while measured code ran elsewhere, read by each \
         such thread at its first instruction (its own count, exact), counted in allocs[#] and \
         alloc[B] (rmp #333); threadStartUp n/a = a window edge fell between such a thread's \
         spawn and its first instruction, so the row's start-up allocations, which are in \
         allocs[#] and alloc[B] if the window holds them, are not known (rmp #337); \
         failed N = runs that failed, were refused or timed out\n",
    );
    // rmp #309: a profiled run's figures are the profiled process's.
    if let Some(note) = profiled_note(std::env::var(crate::ext::PROFILED).ok().as_deref()) {
        out.push_str(&note);
        out.push('\n');
    }
    out.push_str(
        "columns: alloc[B] and allocs[#] count the measured code only; fwkAlloc[B] = bytes the \
         framework allocated inside the window (rmp #246); while a framework section runs and no \
         measured code can run on another thread, every thread's allocations are the \
         framework's, those of lpg's background threads included (rmp #291); the allocations \
         std makes when it starts a framework thread, before the thread runs any framework code \
         (0 to 2 blocks, at most 1 184 B per thread), are the framework's when no measured code \
         can run at the spawn, else measured code in the enclosing rows (the clones of a \
         rate-paced parallel block of several threads, threads started by a parallel or \
         background task's thread, rmp #302, and a background task started while the \
         sequence's earlier background tasks still run, rmp #333), with their count and bytes \
         in the row's notes (threadStartUp); avgHeapStart[B] = live heap at the \
         run's start, avgPeakUp[B] = the run's heap peak above it (rmp #275; the peak counts \
         every live block of the process; n/a below the allocator's counting resolution, 4 KiB \
         x the stripes that counted in the window, rmp #277); avgRSSStart[KiB] and avgHWMUp[KiB] = the \
         same for the resident set (VmRSS, VmHWM); fwk[ms] and fwkCPU[ms] = the framework's \
         sections inside the window, summed over threads (rmp #272; fwkCPU exact, from \
         CLOCK_PROCESS_CPUTIME_ID for a section during which no measured code can run on another \
         thread, so it includes the lpg work the section starts on lpg's threads and lpg's \
         background work meanwhile, rmp #291, and which at a window's edge is the window's own \
         getrusage reading of the same runtime, in µs, rmp #296, else the running thread's \
         CLOCK_THREAD_CPUTIME_ID, rmp #284); user[ms] + sys[ms] = the process's \
         scheduler runtime (getrusage, read right after the CPU clock of every other live \
         thread, which adds a running thread's runtime since its last scheduler tick, rmp #340; \
         a window holds, besides its own CPU, what each other thread running at an edge ran \
         between its clock read and the window's clock, always too much and never too little, \
         at most the time of the line \"other threads at the window edges\" per such thread, never \
         subtracted, rmp #347; larger with perf.counters=true, whose counters are read in that \
         time: median 24.0 µs per running thread against 7.9 µs without them, on an AMD Ryzen 9 \
         5900HX, rmp #348), split between user \
         and sys in proportion to tick samples (the split is sampled, the sum is not; rmp #284); \
         st.read_bytes[B] and \
         st.write_bytes[B] = bytes lpg read and wrote through its Storage, all file kinds \
         (counting Storage, exact; rmp #270); metric[Δ] = a counter's increase, metric[end] = \
         a gauge's value at the end of the last run, metric[samples], [p50], [p99] = a \
         histogram's samples and percentiles (HdrHistogram, 3 significant digits; the exact \
         value for one sample, or for samples of one bucket whose sum is the count times the \
         bucket's lowest or highest value, and within the exact smallest and largest sample \
         otherwise; rmp #274, #288, #292); none is subtracted from another\n",
    );
    out.push_str(PROCESS_IO_NOTE);
    out.push('\n');
    out.push_str(METRICS_SINK_CPU);
    out.push('\n');
    if r.rows.iter().any(|row| row.name.starts_with("GraphDigest")) {
        out.push_str(
            "GraphDigest: lpg's JSON Lines export of the graph into a sink that discards its \
             bytes (no file I/O, no digest in the window); the digest is made from a second \
             export after the window, framework work in the enclosing fwk[ms], fwkCPU[ms] and \
             fwkAlloc[B], lpg's threads included (rmp #287, #291)\n",
        );
    }
    out.push_str(
        "durability: lpg has no mode that turns fsync off, so no durability setting exists\n",
    );
    let failures: Vec<String> = r
        .rows
        .iter()
        .flat_map(|row| {
            row.failures.iter().map(move |(n, round, o)| {
                format!(
                    "  {} run {n} round {}: {} ({})",
                    row.name,
                    round.map_or_else(|| "-".to_owned(), |x| x.to_string()),
                    o.kind(),
                    o.message().unwrap_or("")
                )
            })
        })
        .collect();
    if !failures.is_empty() {
        out.push_str(&format!(
            "failed, refused or timed-out runs ({}):\n",
            failures.len()
        ));
        for f in failures {
            out.push_str(&f);
            out.push('\n');
        }
    }
    let points = run.points();
    let mut seen = std::collections::BTreeSet::new();
    let mut lines = Vec::new();
    for row in &r.rows {
        if seen.insert(row.name.clone())
            && let Some(l) = points.latency(&row.name)
        {
            lines.extend(latency_line(&row.name, l));
        }
    }
    if !lines.is_empty() {
        out.push_str(
            "latency (percentiles: HdrHistogram, 3 significant digits, within the exact smallest \
             and largest run, rmp #292; max: the exact largest run):\n",
        );
        for l in lines {
            out.push_str(&l);
            out.push('\n');
        }
    }
    out
}

/// The report as JSON in the full form, with the run's round now.
#[must_use]
pub fn json(r: &Report, run: &PerfRunData) -> serde_json::Value {
    json_at(r, run.config().round())
}

/// The report as JSON in the full form, at `round`: the value
/// `crate::results::read_expanded` reads back from its compact line in the
/// results file (rmp #289).
#[must_use]
pub fn json_at(r: &Report, round: usize) -> serde_json::Value {
    let rows: Vec<serde_json::Value> = r
        .rows
        .iter()
        .map(|row| {
            serde_json::json!({
                "name": row.name,
                "round": row.round,
                "stats": row.stats.as_ref().map(crate::results::stats_json),
                // rmp #280: the level readings, summed over the runs, kept
                // also for an aggregate of shared runs.
                "levels": row.levels.as_ref().map(|l| {
                    let f = |m: &Measure<u64>| match m {
                        Ok(v) => serde_json::json!(v),
                        Err(e) => serde_json::json!({ "unavailable": e }),
                    };
                    serde_json::json!({
                        "runs": l.runs,
                        "heap_start_bytes_sum": f(&l.heap_start),
                        "rss_kib_sum": f(&l.rss),
                        "start_rss_kib_sum": f(&l.rss_start),
                    })
                }),
                "failures": row.failures.iter().map(|(n, round, o)| serde_json::json!({
                    "run": n, "round": round, "outcome": o.kind(), "message": o.message(),
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    serde_json::json!({
        "type": "report",
        "task": r.kind.command(),
        "prefix": r.prefix,
        "round": round,
        "reported": r.reported,
        "out_of": r.out_of,
        "rows": rows,
    })
}

#[derive(Clone)]
struct ReportTask {
    kind: Kind,
    prefix: Option<String>,
}

impl PerfTask for ReportTask {
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let mut recs = ctx.run.points().records();
        let r = compute(
            self.kind,
            self.prefix.as_deref(),
            recs.by_ref().map(|x| x.stats),
        );
        recs.finish().map_err(TaskError::Fatal)?;
        let text = render(&r, ctx.run);
        ctx.run.log(&text);
        ctx.run.push_report_rows(r, ctx.run.config().round());
        Ok(0)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }

    fn should_not_record_stats(&self) -> bool {
        true
    }

    fn should_never_log_at_start(&self) -> bool {
        true
    }
}

/// Registers the six report tasks.
pub fn register(r: &mut Registry) {
    for kind in [
        Kind::All,
        Kind::SumByName,
        Kind::SumByNameRound,
        Kind::SelectByPref,
        Kind::SumByPref,
        Kind::SumByPrefRound,
    ] {
        r.register(kind.command(), move |s: &TaskSpec| {
            no_params(s)?;
            if kind.prefixed() && s.prefix.is_none() {
                return Err("needs a prefix word".to_owned());
            }
            Ok(Box::new(ReportTask {
                kind,
                prefix: s.prefix.clone(),
            }) as Box<dyn PerfTask>)
        });
    }
}
