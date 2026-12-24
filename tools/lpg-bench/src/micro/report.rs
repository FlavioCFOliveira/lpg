//! `RepMicro`: the report of the micro-benchmarks (rmp #122), per
//! `Micro(...)` task of the statistics since the last `ClearStats`, in
//! order of first appearance:
//!
//! * the batch and the operations per run (the run's records);
//! * time per operation: the mean of each run's elapsed time divided by
//!   its operations, with its standard deviation, coefficient of variation
//!   and *n* (Reporting honesty, rule 1);
//! * allocations and heap bytes per operation, from the process-wide
//!   counting allocator (unavailable with its reason when the probe could
//!   not read it, rule 3);
//! * the probe cost: the calibration's empty interval, which every run's
//!   elapsed time contains, and its share of the mean run (rule 4), with
//!   the `batch` mark when a run was shorter than 100 empty intervals;
//! * the counting allocator's overhead per operation: allocations per
//!   operation × the calibrated overhead per allocation (rule 4; rmp #122
//!   DECISION), which the time per operation contains;
//! * failed runs, which the figures exclude (rule 2), and the `shared` mark
//!   when other work ran in the process during a run: a row of two or more
//!   runs that include a shared one has no allocation figure, unavailable
//!   with [`SHARED_OVERLAP`] (rmp #279): each concurrent run's
//!   process-wide count holds the other runs' allocations too, so their
//!   mean is no run's figure (the rule of `TaskStats::add`, rmp #271).
//!
//! The figures are per operation of the process's runs; the competition
//! runner compares processes on the time per run, which is proportional
//! because every process runs the same batch.

use std::fmt::Write as _;

use crate::probes::SHARED_OVERLAP;
use crate::probes::calibrate::AllocOverhead;
use crate::stats::{Outcome, TaskStats, Welford};
use crate::task::{PerfTask, Registry, TaskCtx, TaskError, TaskSpec, no_params};

/// One row of the report.
#[derive(Debug, Clone, PartialEq)]
pub struct MicroRow {
    /// The task name, `Micro(<name> ...)`.
    pub name: String,
    /// Runs that completed.
    pub runs: u64,
    /// Failed, refused or timed-out runs.
    pub failed: u64,
    /// Smallest and largest operations per run.
    pub ops: (u64, u64),
    /// Time per operation over the runs, ns.
    pub ns_per_op: Welford,
    /// Allocations per operation, mean over the runs, or why unavailable.
    pub allocs_per_op: Result<f64, String>,
    /// Heap bytes allocated per operation, mean over the runs, or why
    /// unavailable.
    pub bytes_per_op: Result<f64, String>,
    /// Mean elapsed time of a run, ns.
    pub run_ns: f64,
    /// A run was shorter than the batching threshold.
    pub needs_batching: bool,
    /// Other work ran in the process during a run.
    pub shared: bool,
}

#[allow(clippy::cast_precision_loss)]
fn per(v: u64, ops: u64) -> f64 {
    v as f64 / ops.max(1) as f64
}

/// The rows of the `Micro(...)` runs of `stats` (a slice, or the records
/// read from the spool), in one pass.
#[must_use]
pub fn compute<I>(stats: I) -> Vec<MicroRow>
where
    I: IntoIterator,
    I::Item: std::borrow::Borrow<TaskStats>,
{
    use std::borrow::Borrow as _;
    let mut rows: Vec<MicroRow> = Vec::new();
    let mut sums: Vec<(f64, f64, Option<String>, Welford)> = Vec::new();
    for item in stats {
        let s: &TaskStats = item.borrow();
        if !s.name.starts_with("Micro(") {
            continue;
        }
        let i = match rows.iter().position(|r| r.name == s.name) {
            Some(i) => i,
            None => {
                rows.push(MicroRow {
                    name: s.name.clone(),
                    runs: 0,
                    failed: 0,
                    ops: (u64::MAX, 0),
                    ns_per_op: Welford::default(),
                    allocs_per_op: Ok(0.0),
                    bytes_per_op: Ok(0.0),
                    run_ns: 0.0,
                    needs_batching: false,
                    shared: false,
                });
                sums.push((0.0, 0.0, None, Welford::default()));
                rows.len() - 1
            }
        };
        let (r, sum) = (&mut rows[i], &mut sums[i]);
        if s.outcome != Outcome::Ok {
            r.failed += 1;
            continue;
        }
        r.runs += 1;
        r.ops = (r.ops.0.min(s.records), r.ops.1.max(s.records));
        r.ns_per_op
            .merge(&Welford::of(per(s.elapsed_ns, s.records)));
        #[allow(clippy::cast_precision_loss)]
        sum.3.merge(&Welford::of(s.elapsed_ns as f64));
        match &s.resources.alloc {
            Ok(a) => {
                sum.0 += per(a.count, s.records);
                sum.1 += per(a.bytes, s.records);
            }
            Err(e) => sum.2 = Some(e.clone()),
        }
        r.needs_batching |= s.needs_batching;
        r.shared |= s.shared;
    }
    for (r, (allocs, bytes, err, run)) in rows.iter_mut().zip(sums) {
        if r.runs == 0 {
            r.ops = (0, 0);
        }
        #[allow(clippy::cast_precision_loss)]
        let n = r.runs.max(1) as f64;
        // rmp #279: an aggregate with a shared run keeps no process-wide
        // figure (`TaskStats::add`, rmp #271).
        let err = if r.shared && r.runs >= 2 {
            Some(SHARED_OVERLAP.to_owned())
        } else {
            err
        };
        match err {
            Some(e) => {
                r.allocs_per_op = Err(e.clone());
                r.bytes_per_op = Err(e);
            }
            None => {
                r.allocs_per_op = Ok(allocs / n);
                r.bytes_per_op = Ok(bytes / n);
            }
        }
        r.run_ns = run.mean;
    }
    rows
}

fn opt(v: Option<f64>, digits: usize) -> String {
    v.map_or_else(|| "n/a".to_owned(), |x| format!("{x:.digits$}"))
}

/// The counting overhead in ns per operation of a row, or why unavailable.
fn alloc_probe(r: &MicroRow, ovh: &Result<AllocOverhead, String>) -> Result<f64, String> {
    let o = ovh.as_ref().map_err(Clone::clone)?;
    let a = r.allocs_per_op.as_ref().map_err(Clone::clone)?;
    Ok(a * if r.shared {
        o.per_alloc_mt_ns()
    } else {
        o.per_alloc_ns()
    })
}

/// The text of the report; `empty_ns` is the calibration's empty interval
/// and `ovh` its counting overhead.
#[must_use]
pub fn render(rows: &[MicroRow], empty_ns: u64, ovh: &Result<AllocOverhead, String>) -> String {
    let mut t = String::from(
        "------------> Report micro-benchmarks (per operation; uncertainty over runs)\n\
         Operation | runs | failed | ops/run | ns/op mean | ns/op sd | cv % | allocs/op | bytes/op | alloc probe ns/op | probe ns | probe % of run | notes\n",
    );
    let mut reasons = Vec::new();
    for r in rows {
        let ops = if r.ops.0 == r.ops.1 {
            r.ops.0.to_string()
        } else {
            format!("{}-{}", r.ops.0, r.ops.1)
        };
        let unavailable = |x: &Result<f64, String>, reasons: &mut Vec<String>| match x {
            Ok(v) => format!("{v:.3}"),
            Err(e) => {
                reasons.push(format!("{}: allocation counts unavailable: {e}", r.name));
                "n/a".to_owned()
            }
        };
        #[allow(clippy::cast_precision_loss)]
        let share = (r.run_ns > 0.0).then(|| 100.0 * empty_ns as f64 / r.run_ns);
        let mut notes = Vec::new();
        if r.needs_batching {
            notes.push("batch");
        }
        if r.shared {
            notes.push("shared");
        }
        if r.runs < 2 {
            notes.push("n<2: no sd");
        }
        let probe = match alloc_probe(r, ovh) {
            Ok(v) => format!("{v:.1}"),
            Err(e) => {
                reasons.push(format!("{}: alloc probe unavailable: {e}", r.name));
                "n/a".to_owned()
            }
        };
        let _ = writeln!(
            t,
            "{} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {}",
            r.name,
            r.runs,
            r.failed,
            ops,
            opt((r.runs > 0).then_some(r.ns_per_op.mean), 1),
            opt(r.ns_per_op.sd(), 1),
            opt(r.ns_per_op.cv_pct(), 2),
            unavailable(&r.allocs_per_op, &mut reasons),
            unavailable(&r.bytes_per_op, &mut reasons),
            probe,
            empty_ns,
            opt(share, 3),
            if notes.is_empty() {
                "-".to_owned()
            } else {
                notes.join(", ")
            },
        );
    }
    t.push_str(
        "notes: probe = the calibration's empty interval, contained in every run's elapsed time; \
         alloc probe = allocs/op × the counting allocator's overhead per allocation (the contended \
         figure, an upper bound, for a shared row), contained in ns/op; batch = a run shorter than \
         100 empty probe intervals: raise batch:; shared = other work ran in the process during a \
         run (a row of several runs that include a shared one has no allocation figure, rmp #279); \
         failed runs are excluded from the figures\n",
    );
    match ovh {
        Ok(o) => {
            let _ = writeln!(
                t,
                "counting allocator overhead: {:.1} ns per allocation on one thread, {:.1} ns with {} \
                 threads allocating at once (calibration)",
                o.per_alloc_ns(),
                o.per_alloc_mt_ns(),
                o.threads
            );
        }
        Err(e) => {
            let _ = writeln!(t, "counting allocator overhead: none: {e}");
        }
    }
    for r in reasons {
        t.push_str(&r);
        t.push('\n');
    }
    t
}

/// The report as JSON for the results file.
#[must_use]
pub fn json(
    rows: &[MicroRow],
    empty_ns: u64,
    ovh: &Result<AllocOverhead, String>,
) -> serde_json::Value {
    let f = |x: &Result<f64, String>| match x {
        Ok(v) => serde_json::json!(v),
        Err(e) => serde_json::json!({ "unavailable": e }),
    };
    serde_json::json!({
        "type": "micro_report",
        "probe_empty_interval_ns": empty_ns,
        "rows": rows.iter().map(|r| serde_json::json!({
            "name": r.name,
            "runs": r.runs,
            "failed": r.failed,
            "ops_per_run": [r.ops.0, r.ops.1],
            "ns_per_op": { "mean": r.ns_per_op.mean, "sd": r.ns_per_op.sd(), "cv_pct": r.ns_per_op.cv_pct(), "n": r.ns_per_op.n },
            "allocs_per_op": f(&r.allocs_per_op),
            "bytes_per_op": f(&r.bytes_per_op),
            "alloc_probe_ns_per_op": f(&alloc_probe(r, ovh)),
            "run_ns_mean": r.run_ns,
            "needs_batching": r.needs_batching,
            "shared": r.shared,
        })).collect::<Vec<_>>(),
    })
}

#[derive(Clone)]
struct RepMicro;

impl PerfTask for RepMicro {
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let mut recs = ctx.run.points().records();
        let rows = compute(recs.by_ref().map(|x| x.stats));
        recs.finish().map_err(TaskError::Fatal)?;
        let c = ctx.run.calibration();
        ctx.run
            .log(&render(&rows, c.empty_interval_ns, &c.alloc_overhead));
        ctx.run
            .push_report(json(&rows, c.empty_interval_ns, &c.alloc_overhead));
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

/// Registers `RepMicro`.
pub fn register(r: &mut Registry) {
    r.register("RepMicro", |s: &TaskSpec| {
        no_params(s)?;
        Ok(Box::new(RepMicro) as Box<dyn PerfTask>)
    });
}
