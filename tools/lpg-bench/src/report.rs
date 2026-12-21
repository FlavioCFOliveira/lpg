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

use hdrhistogram::Histogram;

use crate::probes::Measure;
use crate::probes::alloc::{FREES_UNAVAILABLE, PEAK_UNAVAILABLE};
use crate::run::PerfRunData;
use crate::stats::{Latency, Outcome, TaskStats};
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

/// The text of a column's cell for a row, or why it is unavailable.
type Cell = Box<dyn Fn(&TaskStats) -> Measure<String>>;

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

fn columns(
    metrics: &[String],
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
            cell: Box::new(|s| {
                s.resources
                    .alloc
                    .clone()
                    .map(|a| avg(a.start_bytes, s.num_runs).to_string())
            }),
        },
        Col {
            header: "avgPeakUp[B]".into(),
            io: false,
            cell: Box::new(|s| match &s.resources.alloc {
                Ok(a) if a.peak_available => Ok(avg(a.peak_above_start(), s.num_runs).to_string()),
                Ok(_) => Err(PEAK_UNAVAILABLE.to_owned()),
                Err(e) => Err(e.clone()),
            }),
        },
        Col {
            header: "avgRSS[KiB]".into(),
            io: false,
            cell: Box::new(|s| {
                s.resources
                    .memory
                    .clone()
                    .map(|m| avg(m.rss_kib, s.num_runs).to_string())
            }),
        },
        Col {
            header: "avgRSSStart[KiB]".into(),
            io: false,
            cell: Box::new(|s| {
                s.resources
                    .memory
                    .clone()
                    .map(|m| avg(m.start_rss_kib, s.num_runs).to_string())
            }),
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
                    .map(|f| format!("{:.3}", (f.cpu.user_us + f.cpu.sys_us) as f64 / 1e3))
            }),
        },
        Col {
            header: "read_bytes[B]".into(),
            io: true,
            cell: Box::new(|s| s.resources.io.clone().map(|i| i.read_bytes.to_string())),
        },
        Col {
            header: "write_bytes[B]".into(),
            io: true,
            cell: Box::new(|s| s.resources.io.clone().map(|i| i.write_bytes.to_string())),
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
        for (i, (name, _)) in crate::probes::hw::EVENTS.iter().enumerate() {
            c.push(Col {
                header: format!("{name}[#]"),
                io: false,
                cell: Box::new(move |s| {
                    s.resources
                        .hw
                        .clone()
                        .map(|h| h.values[i].count.to_string())
                }),
            });
        }
    }
    for m in metrics {
        let name = m.clone();
        c.push(Col {
            header: format!("{m}[Δ]"),
            io: false,
            cell: Box::new(move |s| {
                Ok(s.resources
                    .metrics
                    .get(&name)
                    .map_or_else(|| "0".to_owned(), |d| d.value().to_string()))
            }),
        });
    }
    c
}

/// Whether the counting allocator's overhead on the runs of `s` (its
/// allocation count times the calibrated cost per allocation, the
/// `allocProbe` column) exceeds 1 % of their elapsed time: the probe
/// overhead rule of rmp #129 (TS-30 Measurement model, Probe overhead).
/// The `batch` note covers the timer probe; batching does not lower this
/// share, which grows with the allocations per run, so the row is flagged.
fn alloc_probe_above_1pct(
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
    }
    if failed > 0 {
        n.push(format!("failed {failed}"));
    }
    n.join(",")
}

fn latency_line(name: &str, l: &Latency) -> Vec<String> {
    let q = |h: &Histogram<u64>| {
        let us = |v: u64| {
            #[allow(clippy::cast_precision_loss)]
            let x = v as f64 / 1e3;
            format!("{x:.1}")
        };
        format!(
            "n={} p50={} p90={} p99={} p99.9={} max={}",
            h.len(),
            us(h.value_at_quantile(0.5)),
            us(h.value_at_quantile(0.9)),
            us(h.value_at_quantile(0.99)),
            us(h.value_at_quantile(0.999)),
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
    let mut unavailable: BTreeMap<String, String> = BTreeMap::new();
    let mut table: Vec<Vec<String>> = Vec::new();
    for row in &r.rows {
        let mut line = vec![
            row.name.clone(),
            row.round.map_or_else(|| "-".to_owned(), |x| x.to_string()),
        ];
        line.extend(cfg.round_values(row.round));
        for c in &cols {
            match &row.stats {
                Some(s) => match (c.cell)(s) {
                    Ok(v) => line.push(v),
                    Err(e) => {
                        unavailable.entry(c.header.clone()).or_insert(e);
                        line.push("n/a".into());
                    }
                },
                None => line.push("-".into()),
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
        "probe overhead inside each run: {} ns elapsed, {} µs CPU, {} allocations ({} B), rchar {} B, syscr {} (calibration medians)\n",
        c.empty_interval_ns,
        c.residual_cpu_us,
        c.residual_allocs,
        c.residual_alloc_bytes,
        c.residual_rchar,
        c.residual_syscr
    ));
    out.push_str(&c.alloc_overhead_text());
    out.push('\n');
    out.push_str(&run.framework_runs().text());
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
    for (col, why) in &unavailable {
        out.push_str(&format!("n/a in {col}: {why}\n"));
    }
    out.push_str(
        "notes: shared = process-wide figures shared with concurrent tasks; batch = shorter than \
         100 empty probe intervals, batch as { X > : N; allocProbe>1% = the counting allocator \
         added more than 1 % to the elapsed time (allocProbe column; alloc.count=false times \
         without it); multiplexed = hardware counters not on the PMU the whole time; failed N = runs that failed, were refused or timed out\n",
    );
    out.push_str(
        "columns: alloc[B] and allocs[#] count the measured code only; fwkAlloc[B] = bytes the \
         framework allocated inside the window (rmp #246); avgHeapStart[B] = live heap at the \
         run's start, avgPeakUp[B] = the run's heap peak above it (rmp #275; the peak counts \
         every live block of the process); avgRSSStart[KiB] and avgHWMUp[KiB] = the same for \
         the resident set (VmRSS, VmHWM); fwk[ms] and fwkCPU[ms] = the framework's sections \
         inside the window, summed over threads (rmp #272); none is subtracted from another\n",
    );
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
    let lat = points.latency();
    let mut seen = std::collections::BTreeSet::new();
    let mut lines = Vec::new();
    for row in &r.rows {
        if seen.insert(row.name.clone())
            && let Some(l) = lat.get(&row.name)
        {
            lines.extend(latency_line(&row.name, l));
        }
    }
    if !lines.is_empty() {
        out.push_str("latency (HdrHistogram, 3 significant digits):\n");
        for l in lines {
            out.push_str(&l);
            out.push('\n');
        }
    }
    out
}

/// The report as JSON for the results file.
#[must_use]
pub fn json(r: &Report, run: &PerfRunData) -> serde_json::Value {
    let rows: Vec<serde_json::Value> = r
        .rows
        .iter()
        .map(|row| {
            serde_json::json!({
                "name": row.name,
                "round": row.round,
                "stats": row.stats.as_ref().map(crate::results::stats_json),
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
        "round": run.config().round(),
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
        ctx.run.push_report(json(&r, ctx.run));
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
