//! The results file (TS-30 Benchmark framework, Reports, Results file; rmp
//! #116): `LPG_BENCH_RESULTS_DIR/<run-id>/results.jsonl`, JSON Lines of
//! the run header (the `.alg` text, the resolved properties, the seed, the
//! environment record, the calibration), every task stat, every latency
//! histogram, every report's rows, and the run's end. A histogram is
//! stored as its recorded `(value, count)` buckets
//! (`HistogramIterator::recorded`); recording them again gives the same
//! histogram, so its percentiles parse back exactly ([`histogram_from_json`]).
//! The result checks of the run ([`crate::task::TaskCtx::check`]) follow
//! as `check` lines, which the competition runner compares across
//! processes (rmp #121).

use std::io::Write as _;
use std::path::{Path, PathBuf};

use hdrhistogram::Histogram;
use serde_json::{Value, json};

use crate::probes::{Measure, Resources};
use crate::run::PerfRunData;
use crate::stats::TaskStats;

fn measure<T>(m: &Measure<T>, f: impl FnOnce(&T) -> Value) -> Value {
    match m {
        Ok(v) => f(v),
        Err(e) => json!({ "unavailable": e }),
    }
}

/// A run's resources as JSON; an unavailable figure is
/// `{"unavailable": "<reason>"}`.
#[must_use]
pub fn resources_json(r: &Resources) -> Value {
    json!({
        "cpu": measure(&r.cpu, |c| json!({
            "user_us": c.user_us, "sys_us": c.sys_us, "minflt": c.minflt, "majflt": c.majflt,
            "nvcsw": c.nvcsw, "nivcsw": c.nivcsw,
        })),
        "alloc": measure(&r.alloc, |a| json!({
            "count": a.count, "bytes": a.bytes, "freed_bytes": a.freed_bytes,
            "framework_count": a.framework_count, "framework_bytes": a.framework_bytes,
            "frees": { "unavailable": crate::probes::alloc::FREES_UNAVAILABLE },
            "start_bytes": a.start_bytes,
            "peak_bytes": if a.peak_available { json!(a.peak_bytes) }
                else { json!({ "unavailable": crate::probes::alloc::PEAK_UNAVAILABLE }) },
            "peak_above_start_bytes": match a.peak_above_start_measured() {
                Ok(v) => json!(v),
                Err(e) => json!({ "unavailable": e }),
            },
            "peak_threads": a.peak_threads,
            "peak_resolution_bytes": a.peak_resolution_bytes(),
            "live_blocks": a.live_blocks,
        })),
        "memory": measure(&r.memory, |m| json!({
            "rss_kib": m.rss_kib, "hwm_kib": m.hwm_kib, "start_rss_kib": m.start_rss_kib,
            "threads": m.threads, "start_threads": m.start_threads,
            "hwm_above_start_kib": match crate::probes::procfs::peak_per_interval() {
                Ok(()) => json!(m.peak_above_start_kib()),
                Err(e) => json!({ "unavailable": format!("VmHWM is the process's peak: {e}") }),
            },
        })),
        "io": measure(&r.io, |i| json!({
            "rchar": i.rchar, "wchar": i.wchar, "syscr": i.syscr, "syscw": i.syscw,
            "read_bytes": i.read_bytes, "write_bytes": i.write_bytes,
        })),
        "storage": measure(&r.storage, |s| {
            let kinds: serde_json::Map<String, Value> = crate::probes::storage::FileKind::ALL
                .iter()
                .zip(s.kinds.iter())
                .map(|(k, c)| (k.name().to_owned(), json!({
                    "reads": c.reads, "read_bytes": c.read_bytes, "writes": c.writes,
                    "write_bytes": c.write_bytes, "sync_data": c.syncs,
                })))
                .collect();
            json!({ "kinds": kinds, "sync_dir": s.sync_dir })
        }),
        "space_bytes": measure(&r.space, |v| json!(v)),
        "metrics": r.metrics.iter().map(|(k, v)| (k.clone(), match v {
            crate::probes::metrics::MetricDelta::Counter(c) => json!({ "counter": c }),
            crate::probes::metrics::MetricDelta::Gauge(g) => json!({ "gauge": g }),
            crate::probes::metrics::MetricDelta::Histogram(h) => json!({
                "count": h.count, "sum": h.sum, "p50": h.value_at_quantile(0.5),
                "p99": h.value_at_quantile(0.99), "max": h.max(),
            }),
        })).collect::<serde_json::Map<String, Value>>(),
        "hw": measure(&r.hw, |h| {
            let m: serde_json::Map<String, Value> = crate::probes::hw::EVENTS
                .iter()
                .zip(h.values.iter())
                .map(|((n, _), v)| ((*n).to_owned(), json!({
                    "count": v.count, "enabled_ns": v.enabled_ns, "running_ns": v.running_ns,
                })))
                .collect();
            Value::Object(m)
        }),
        "threads_created": measure(&r.spawns, |v| json!(v)),
        "framework": measure(&r.framework, |f| json!({
            "sections": f.sections, "runs": f.runs, "elapsed_ns": f.elapsed_ns,
            "user_us": f.cpu.user_us, "sys_us": f.cpu.sys_us, "minflt": f.cpu.minflt,
            "nvcsw": f.cpu.nvcsw, "nivcsw": f.cpu.nivcsw,
        })),
        "threads": r.threads.iter().map(|(n, u, s)| json!({ "name": n, "utime_ticks": u, "stime_ticks": s })).collect::<Vec<_>>(),
        // rmp #271: an aggregate of shared runs sums no process-wide
        // figure; its metrics and thread ticks are empty for that reason.
        "process_wide": if r.overlap { json!({ "unavailable": crate::probes::SHARED_OVERLAP }) }
            else { json!("measured") },
    })
}

/// A task stat as JSON.
#[must_use]
pub fn stats_json(s: &TaskStats) -> Value {
    json!({
        "name": s.name,
        "depth": s.depth,
        "line": s.line,
        "thread": s.thread,
        "tid": s.tid,
        "run": s.run_num,
        "round": s.round,
        "start_ns": s.start_ns,
        "mono_start_ns": s.mono_start_ns,
        "mono_end_ns": s.mono_end_ns,
        "elapsed_ns": s.elapsed_ns,
        "parallel_tasks": s.parallel_tasks,
        "records": s.records,
        "runs": s.num_runs,
        "elapsed_welford": { "n": s.elapsed.n, "mean_ns": s.elapsed.mean, "m2": s.elapsed.m2,
            "sd_ns": s.elapsed.sd(), "cv_pct": s.elapsed.cv_pct() },
        "counts_by_time": s.counts_by_time.as_ref().map(|c| json!({ "step_ms": c.step_ms, "counts": c.counts })),
        "resources": resources_json(&s.resources),
        "shared": s.shared,
        "needs_batching": s.needs_batching,
        "outcome": s.outcome.kind(),
        "message": s.outcome.message(),
        "failed": s.failed,
        "category": s.label.as_ref().map(|l| l.category.as_str()),
        "task": s.label.as_ref().map(|l| l.task.as_str()),
    })
}

/// A latency distribution as JSON: its recorded buckets (as an
/// `HdrHistogram` at 3 significant digits holding its samples records
/// them), its percentiles, and its exact maximum (rmp #262, #274).
#[must_use]
pub fn histogram_json(task: &str, kind: &str, d: &crate::stats::Distribution) -> Value {
    let mut h = Histogram::<u64>::new(3).expect("3 significant digits are valid");
    for &(v, n) in &d.buckets().buckets {
        // Each bucket's lowest equivalent value stands for its samples.
        let _ = h.record_n(v, n);
    }
    let buckets: Vec<[u64; 2]> = h
        .iter_recorded()
        .map(|v| [v.value_iterated_to(), v.count_at_value()])
        .collect();
    json!({
        "type": "histogram",
        "task": task,
        "kind": kind,
        "unit": "ns",
        "significant_digits": 3,
        "count": h.len(),
        "p50": h.value_at_quantile(0.5),
        "p90": h.value_at_quantile(0.9),
        "p99": h.value_at_quantile(0.99),
        "p999": h.value_at_quantile(0.999),
        "max": d.max(),
        "max_exact": true,
        "buckets": buckets,
    })
}

/// Rebuilds a histogram from [`histogram_json`].
///
/// # Errors
///
/// Malformed buckets.
pub fn histogram_from_json(v: &Value) -> Result<Histogram<u64>, String> {
    let mut h = Histogram::<u64>::new(3).map_err(|e| e.to_string())?;
    for b in v
        .get("buckets")
        .and_then(Value::as_array)
        .ok_or("no buckets")?
    {
        let pair = b.as_array().ok_or("a bucket is not an array")?;
        let (Some(val), Some(n)) = (
            pair.first().and_then(Value::as_u64),
            pair.get(1).and_then(Value::as_u64),
        ) else {
            return Err("a bucket is not [value, count]".to_owned());
        };
        h.record_n(val, n).map_err(|e| e.to_string())?;
    }
    Ok(h)
}

/// Writes the results file of `run` into `dir` (created if needed);
/// `header` is the run line, `end` the end line.
///
/// # Errors
///
/// The file cannot be written.
pub fn write(
    dir: &Path,
    run: &PerfRunData,
    header: &Value,
    end: &Value,
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let path = dir.join("results.jsonl");
    let f = std::fs::File::create(&path).map_err(|e| format!("create {}: {e}", path.display()))?;
    let mut w = std::io::BufWriter::new(f);
    let mut line = |v: &Value| -> Result<(), String> {
        serde_json::to_writer(&mut w, v).map_err(|e| format!("write {}: {e}", path.display()))?;
        w.write_all(b"\n")
            .map_err(|e| format!("write {}: {e}", path.display()))
    };
    line(header)?;
    // One run at a time from the spool (rmp #124 FINDING): the records of
    // a long run do not fit in memory.
    let mut archive = run.points().archive_records();
    for r in archive.by_ref() {
        let mut v = stats_json(&r.stats);
        v["type"] = json!("task_stat");
        line(&v)?;
    }
    archive.finish()?;
    let hist = run.points().latency_archive();
    for (name, l) in &hist {
        line(&histogram_json(name, "service", &l.service))?;
        if !l.response.is_empty() {
            line(&histogram_json(name, "response", &l.response))?;
        }
    }
    for r in run.reports() {
        line(&r)?;
    }
    for (key, value) in run.checks() {
        line(&json!({ "type": "check", "key": key, "value": value }))?;
    }
    line(end)?;
    drop(line);
    w.flush()
        .map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(path)
}

/// Reads a results file into its JSON lines.
///
/// # Errors
///
/// The file cannot be read, or a line is not JSON.
pub fn read(path: &Path) -> Result<Vec<Value>, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    text.lines()
        .enumerate()
        .map(|(i, l)| {
            serde_json::from_str(l).map_err(|e| format!("{} line {}: {e}", path.display(), i + 1))
        })
        .collect()
}

/// Calls `f` on each line of the results file at `path`, parsed, one at a
/// time: a long run's file (765 MB and 312 350 task runs for
/// `ldbc-snb/interactive-mix.alg`, long-run step 2) does not fit in memory
/// as a whole once parsed, which [`read`] needs.
///
/// # Errors
///
/// The file cannot be read, a line is malformed, or `f` fails.
pub fn for_each_line(
    path: &Path,
    mut f: impl FnMut(Value) -> Result<(), String>,
) -> Result<(), String> {
    use std::io::BufRead as _;
    let file = std::fs::File::open(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    for (i, l) in std::io::BufReader::new(file).lines().enumerate() {
        let l = l.map_err(|e| format!("read {}: {e}", path.display()))?;
        let v = serde_json::from_str(&l)
            .map_err(|e| format!("{} line {}: {e}", path.display(), i + 1))?;
        f(v)?;
    }
    Ok(())
}

/// The UTC civil date and time of `secs` since the epoch (Howard
/// Hinnant's `civil_from_days`): year, month, day, hour, minute, second.
#[must_use]
pub fn utc_civil(secs: u64) -> (i64, i64, i64, u64, u64, u64) {
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d, rem / 3600, (rem % 3600) / 60, rem % 60)
}

/// `YYYYMMDDTHHMMSSZ`, the date part of run ids.
#[must_use]
pub fn utc_stamp(secs: u64) -> String {
    let (y, m, d, hh, mm, ss) = utc_civil(secs);
    format!("{y:04}{m:02}{d:02}T{hh:02}{mm:02}{ss:02}Z")
}

/// ISO 8601 `YYYY-MM-DDTHH:MM:SSZ`, the date of history records.
#[must_use]
pub fn utc_iso(secs: u64) -> String {
    let (y, m, d, hh, mm, ss) = utc_civil(secs);
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
}

/// Seconds since the epoch now (0 if the clock is before it).
#[must_use]
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}
