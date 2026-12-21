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
//!
//! **Compact task runs** (rmp #264, from rmp #258 FINDING F8: 2.2-3.0 KB
//! per task run, mostly constant text). The run header holds `reasons`,
//! the unavailability reasons that are constant for the whole run
//! ([`reasons_json`]: the allocator's missing free events, the switched-off
//! hardware counters and thread creations, the unwalked work directory,
//! the peak limits), each once under a short key. In a `task_stat` line's
//! `resources`, a figure unavailable for one of them is
//! `{"unavailable_ref": "<key>"}` instead of `{"unavailable": "<text>"}`,
//! and a storage file kind whose counts are all zero is left out of
//! `storage.kinds`. [`expand`] restores the full form exactly (the round
//! trip is tested), and every reader of task runs reads them through it
//! or through [`crate::competition::Sample::from_json_in`]: the figures
//! and the reasons a reader shows are the same as from the full form. A
//! file written before rmp #264 has neither, and reads unchanged.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use hdrhistogram::Histogram;
use serde_json::{Value, json};

use crate::competition::{ProcessResults, Sample};
use crate::probes::{Measure, Resources};
use crate::run::PerfRunData;
use crate::stats::TaskStats;

/// The JSON text of a task-run line or of its resources, written straight
/// from the statistics (rmp #264: building each line as a
/// `serde_json::Value` first, then serialising it, was most of the time
/// `run` spent writing its results file, rmp #258 FINDING F7). Keys are
/// written in sorted order, as a `serde_json::Value` object holds them.
/// With `keys`, the line is in the compact form (module documentation,
/// Compact task runs).
struct Line<'a> {
    b: Vec<u8>,
    /// Whether the next key of each open object is its first.
    first: Vec<bool>,
    keys: Option<&'a std::collections::HashMap<&'a str, &'a str>>,
}

impl<'a> Line<'a> {
    fn new(keys: Option<&'a std::collections::HashMap<&'a str, &'a str>>) -> Line<'a> {
        Line {
            b: Vec::with_capacity(4096),
            first: Vec::new(),
            keys,
        }
    }

    fn open(&mut self) {
        self.b.push(b'{');
        self.first.push(true);
    }

    fn close(&mut self) {
        self.b.push(b'}');
        self.first.pop();
    }

    /// Writes `"k":`, after a comma unless it is the object's first key.
    fn key(&mut self, k: &str) {
        if let Some(f) = self.first.last_mut() {
            if !*f {
                self.b.push(b',');
            }
            *f = false;
        }
        self.scalar(k);
        self.b.push(b':');
    }

    /// A JSON scalar, as `serde_json` writes it (a non-finite float is
    /// `null`, as in a `serde_json::Value`).
    fn scalar<T: serde::Serialize + ?Sized>(&mut self, v: &T) {
        // Writing a scalar into a `Vec` cannot fail.
        let _ = serde_json::to_writer(&mut self.b, v);
    }

    fn field<T: serde::Serialize + ?Sized>(&mut self, k: &str, v: &T) {
        self.key(k);
        self.scalar(v);
    }

    /// `{"unavailable": reason}`, or its reference in the compact form.
    fn reason(&mut self, k: &str, reason: &str) {
        self.key(k);
        self.open();
        match self.keys.and_then(|m| m.get(reason)) {
            Some(r) => self.field("unavailable_ref", *r),
            None => self.field("unavailable", reason),
        }
        self.close();
    }

    /// `k` with `f`'s value, or the reason it is unavailable.
    fn measure<T>(&mut self, k: &str, m: &Measure<T>, f: impl FnOnce(&mut Self, &T)) {
        match m {
            Ok(v) => {
                self.key(k);
                f(self, v);
            }
            Err(e) => self.reason(k, e),
        }
    }

    /// `k` with an object whose fields `f` writes.
    fn object(&mut self, k: &str, f: impl FnOnce(&mut Self)) {
        self.key(k);
        self.open();
        f(self);
        self.close();
    }

    fn resources(&mut self, r: &Resources) {
        use crate::probes::alloc;
        self.open();
        self.measure("alloc", &r.alloc, |w, a| {
            w.open();
            w.field("bytes", &a.bytes);
            w.field("count", &a.count);
            w.field("framework_bytes", &a.framework_bytes);
            w.field("framework_count", &a.framework_count);
            w.field("freed_bytes", &a.freed_bytes);
            w.reason("frees", alloc::FREES_UNAVAILABLE);
            w.field("live_blocks", &a.live_blocks);
            match a.peak_above_start_measured() {
                Ok(v) => w.field("peak_above_start_bytes", &v),
                Err(e) => w.reason("peak_above_start_bytes", &e),
            }
            if a.peak_available {
                w.field("peak_bytes", &a.peak_bytes);
            } else {
                w.reason("peak_bytes", alloc::PEAK_UNAVAILABLE);
            }
            w.field("peak_resolution_bytes", &a.peak_resolution_bytes());
            w.field("peak_threads", &a.peak_threads);
            w.field("start_bytes", &a.start_bytes);
            w.close();
        });
        self.measure("cpu", &r.cpu, |w, c| {
            w.open();
            w.field("majflt", &c.majflt);
            w.field("minflt", &c.minflt);
            w.field("nivcsw", &c.nivcsw);
            w.field("nvcsw", &c.nvcsw);
            w.field("sys_us", &c.sys_us);
            w.field("user_us", &c.user_us);
            w.close();
        });
        self.measure("framework", &r.framework, |w, f| {
            w.open();
            w.field("elapsed_ns", &f.elapsed_ns);
            w.field("minflt", &f.cpu.minflt);
            w.field("nivcsw", &f.cpu.nivcsw);
            w.field("nvcsw", &f.cpu.nvcsw);
            w.field("runs", &f.runs);
            w.field("sections", &f.sections);
            w.field("sys_us", &f.cpu.sys_us);
            w.field("user_us", &f.cpu.user_us);
            w.close();
        });
        self.measure("hw", &r.hw, |w, h| {
            let mut ev: Vec<(&str, &crate::probes::hw::HwValue)> = crate::probes::hw::EVENTS
                .iter()
                .zip(h.values.iter())
                .map(|((n, _), v)| (*n, v))
                .collect();
            ev.sort_by_key(|e| e.0);
            w.open();
            for (n, v) in ev {
                w.object(n, |w| {
                    w.field("count", &v.count);
                    w.field("enabled_ns", &v.enabled_ns);
                    w.field("running_ns", &v.running_ns);
                });
            }
            w.close();
        });
        self.measure("io", &r.io, |w, i| {
            w.open();
            w.field("rchar", &i.rchar);
            w.field("read_bytes", &i.read_bytes);
            w.field("syscr", &i.syscr);
            w.field("syscw", &i.syscw);
            w.field("wchar", &i.wchar);
            w.field("write_bytes", &i.write_bytes);
            w.close();
        });
        self.measure("memory", &r.memory, |w, m| {
            w.open();
            match crate::probes::procfs::peak_per_interval() {
                Ok(()) => w.field("hwm_above_start_kib", &m.peak_above_start_kib()),
                Err(e) => w.reason("hwm_above_start_kib", &hwm_reason(&e)),
            }
            w.field("hwm_kib", &m.hwm_kib);
            w.field("rss_kib", &m.rss_kib);
            w.field("start_rss_kib", &m.start_rss_kib);
            w.field("start_threads", &m.start_threads);
            w.field("threads", &m.threads);
            w.close();
        });
        self.object("metrics", |w| {
            for (k, v) in &r.metrics {
                w.object(k, |w| match v {
                    crate::probes::metrics::MetricDelta::Counter(c) => w.field("counter", c),
                    crate::probes::metrics::MetricDelta::Gauge(g) => w.field("gauge", g),
                    crate::probes::metrics::MetricDelta::Histogram(h) => {
                        w.field("count", &h.count);
                        w.field("max", &h.max());
                        w.field("p50", &h.value_at_quantile(0.5));
                        w.field("p99", &h.value_at_quantile(0.99));
                        w.field("sum", &h.sum);
                    }
                });
            }
        });
        // rmp #271: an aggregate of shared runs sums no process-wide
        // figure; its metrics and thread ticks are empty for that reason.
        if r.overlap {
            self.reason("process_wide", crate::probes::SHARED_OVERLAP);
        } else {
            self.field("process_wide", "measured");
        }
        self.measure("space_bytes", &r.space, |w, v| w.scalar(v));
        self.measure("storage", &r.storage, |w, s| {
            let mut kinds: Vec<(&str, &crate::probes::storage::KindCounts)> =
                crate::probes::storage::FileKind::ALL
                    .iter()
                    .zip(s.kinds.iter())
                    .map(|(k, c)| (k.name(), c))
                    // The compact form leaves out a kind whose counts are
                    // all zero.
                    .filter(|(_, c)| {
                        w.keys.is_none()
                            || c.reads != 0
                            || c.read_bytes != 0
                            || c.writes != 0
                            || c.write_bytes != 0
                            || c.syncs != 0
                    })
                    .collect();
            kinds.sort_by_key(|k| k.0);
            w.open();
            w.object("kinds", |w| {
                for (n, c) in kinds {
                    w.object(n, |w| {
                        w.field("read_bytes", &c.read_bytes);
                        w.field("reads", &c.reads);
                        w.field("sync_data", &c.syncs);
                        w.field("write_bytes", &c.write_bytes);
                        w.field("writes", &c.writes);
                    });
                }
            });
            w.field("sync_dir", &s.sync_dir);
            w.close();
        });
        self.key("threads");
        self.b.push(b'[');
        for (i, (n, u, s)) in r.threads.iter().enumerate() {
            if i > 0 {
                self.b.push(b',');
            }
            self.open();
            self.field("name", n);
            self.field("stime_ticks", s);
            self.field("utime_ticks", u);
            self.close();
        }
        self.b.push(b']');
        self.measure("threads_created", &r.spawns, |w, v| w.scalar(v));
        self.close();
    }

    /// A task stat; with `kind`, its `type` field too.
    fn stats(&mut self, s: &TaskStats, kind: Option<&str>) {
        self.open();
        self.field("category", &s.label.as_ref().map(|l| l.category.as_str()));
        match &s.counts_by_time {
            Some(c) => self.object("counts_by_time", |w| {
                w.field("counts", &c.counts);
                w.field("step_ms", &c.step_ms);
            }),
            None => self.field("counts_by_time", &()),
        }
        self.field("depth", &s.depth);
        self.field("elapsed_ns", &s.elapsed_ns);
        self.object("elapsed_welford", |w| {
            w.field("cv_pct", &s.elapsed.cv_pct());
            w.field("m2", &s.elapsed.m2);
            w.field("mean_ns", &s.elapsed.mean);
            w.field("n", &s.elapsed.n);
            w.field("sd_ns", &s.elapsed.sd());
        });
        self.field("failed", &s.failed);
        self.field("line", &s.line);
        self.field("message", &s.outcome.message());
        self.field("mono_end_ns", &s.mono_end_ns);
        self.field("mono_start_ns", &s.mono_start_ns);
        self.field("name", &s.name);
        self.field("needs_batching", &s.needs_batching);
        self.field("outcome", s.outcome.kind());
        self.field("parallel_tasks", &s.parallel_tasks);
        self.field("records", &s.records);
        self.key("resources");
        self.resources(&s.resources);
        self.field("round", &s.round);
        self.field("run", &s.run_num);
        self.field("runs", &s.num_runs);
        self.field("shared", &s.shared);
        self.field("start_ns", &s.start_ns);
        self.field("task", &s.label.as_ref().map(|l| l.task.as_str()));
        self.field("thread", &s.thread);
        self.field("tid", &s.tid);
        if let Some(k) = kind {
            self.field("type", k);
        }
        self.close();
    }

    /// The text as a `serde_json::Value`.
    fn value(&self) -> Value {
        serde_json::from_slice(&self.b).expect("`Line` writes well-formed JSON")
    }
}

/// A run's resources as JSON; an unavailable figure is
/// `{"unavailable": "<reason>"}`.
#[must_use]
pub fn resources_json(r: &Resources) -> Value {
    let mut w = Line::new(None);
    w.resources(r);
    w.value()
}

/// A task stat as JSON.
#[must_use]
pub fn stats_json(s: &TaskStats) -> Value {
    let mut w = Line::new(None);
    w.stats(s, None);
    w.value()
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

/// The reason table of a run header (module documentation, Compact task
/// runs): key to text, for each unavailability reason that is the same
/// for every task run of `run`.
#[must_use]
pub fn reasons_json(run: &PerfRunData) -> Value {
    use crate::probes::alloc;
    let mut m = serde_json::Map::new();
    let mut put = |k: &str, t: &str| {
        m.insert(k.to_owned(), json!(t));
    };
    put("frees", alloc::FREES_UNAVAILABLE);
    put("peak_windows", alloc::PEAK_UNAVAILABLE);
    put("peak_resolution", alloc::PEAK_BELOW_RESOLUTION);
    put("peak_threads", alloc::PEAK_THREADS_UNKNOWN);
    put("alloc_off", alloc::NOT_COUNTED);
    put("space", crate::probes::SPACE_NOT_MEASURED);
    put("shared", crate::probes::SHARED_OVERLAP);
    if let Err(e) = crate::probes::procfs::peak_per_interval() {
        put("hwm", &hwm_reason(&e));
    }
    if let Err(e) = run.probes().hw_status() {
        put("hw", &e);
    }
    if let Err(e) = run.probes().spawns_status() {
        put("spawns", &e);
    }
    Value::Object(m)
}

/// Why `hwm_above_start_kib` is unavailable when `VmHWM` cannot be reset.
fn hwm_reason(e: &str) -> String {
    format!("VmHWM is the process's peak: {e}")
}

/// The storage counts of one file kind, in [`resources_json`]'s order.
const KIND_FIELDS: [&str; 5] = ["reads", "read_bytes", "writes", "write_bytes", "sync_data"];

/// The reverse of a header's `reasons`: text to key.
fn reason_keys(header: &Value) -> std::collections::HashMap<&str, &str> {
    header
        .get("reasons")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, t)| Some((t.as_str()?, k.as_str())))
                .collect()
        })
        .unwrap_or_default()
}

/// The reason of `{"unavailable_ref": key}` from the run header's
/// `reasons` (module documentation, Compact task runs); a key the header
/// does not hold gives a reason saying so.
#[must_use]
pub fn reason_of(reasons: Option<&Value>, key: &Value) -> String {
    match key
        .as_str()
        .and_then(|k| reasons?.get(k))
        .and_then(Value::as_str)
    {
        Some(t) => t.to_owned(),
        None => format!("unavailable: reason {key} is not in the run header's reasons"),
    }
}

/// Restores the full form of a `task_stat` line written in the compact
/// form, with `header`, its run's `run` line (module documentation,
/// Compact task runs): every `unavailable_ref` becomes the `unavailable`
/// reason it names, and every storage file kind left out comes back with
/// zero counts. A line already in the full form is unchanged.
pub fn expand(v: &mut Value, header: &Value) {
    fn walk(v: &mut Value, reasons: Option<&Value>) {
        match v {
            Value::Object(m) => {
                if m.len() == 1
                    && let Some(k) = m.get("unavailable_ref")
                {
                    *v = json!({ "unavailable": reason_of(reasons, k) });
                    return;
                }
                for x in m.values_mut() {
                    walk(x, reasons);
                }
            }
            Value::Array(a) => {
                for x in a {
                    walk(x, reasons);
                }
            }
            _ => {}
        }
    }
    let Some(r) = v.get_mut("resources") else {
        return;
    };
    walk(r, header.get("reasons"));
    if let Some(kinds) = r
        .get_mut("storage")
        .and_then(|s| s.get_mut("kinds"))
        .and_then(Value::as_object_mut)
    {
        for k in crate::probes::storage::FileKind::ALL {
            kinds.entry(k.name()).or_insert_with(|| {
                Value::Object(
                    KIND_FIELDS
                        .iter()
                        .map(|f| ((*f).to_owned(), json!(0)))
                        .collect(),
                )
            });
        }
    }
}

/// [`write_collecting`] without the collected results.
///
/// # Errors
///
/// As [`write_collecting`].
pub fn write(
    dir: &Path,
    run: &PerfRunData,
    header: &Value,
    end: &Value,
) -> Result<PathBuf, String> {
    write_collecting(dir, run, header, end).map(|(p, _)| p)
}

/// Writes the results file of `run` into `dir` (created if needed);
/// `header` is the run line, `end` the end line. Returns its path and,
/// built in the same pass from the lines as written, the
/// [`ProcessResults`] that [`ProcessResults::from_file`] reads back from
/// it (rmp #264: reading the file again took 13 % of a small suite's wall
/// time, and 20-33 % of record-heavy night runs, rmp #258 FINDING F7).
///
/// # Errors
///
/// The file cannot be written, or a task run's line is malformed.
pub fn write_collecting(
    dir: &Path,
    run: &PerfRunData,
    header: &Value,
    end: &Value,
) -> Result<(PathBuf, ProcessResults), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let path = dir.join("results.jsonl");
    let f = std::fs::File::create(&path).map_err(|e| format!("create {}: {e}", path.display()))?;
    let mut w = std::io::BufWriter::new(f);
    let err = |e: &dyn std::fmt::Display| format!("write {}: {e}", path.display());
    let line = |w: &mut std::io::BufWriter<std::fs::File>, v: &Value| -> Result<(), String> {
        serde_json::to_writer(&mut *w, v).map_err(|e| err(&e))?;
        w.write_all(b"\n").map_err(|e| err(&e))
    };
    let mut out = ProcessResults::default();
    let mut rest = Vec::new();
    let mut take = |out: &mut ProcessResults, v: &Value| -> Result<(), String> {
        out.take_line(v)?;
        // The lines `history::diagnosis` reads.
        if matches!(
            v.get("type").and_then(Value::as_str),
            Some("cache" | "cache_sweep" | "attribution")
        ) {
            rest.push(v.clone());
        }
        Ok(())
    };
    line(&mut w, header)?;
    take(&mut out, header)?;
    let keys = reason_keys(header);
    // One run at a time from the spool (rmp #124 FINDING): the records of
    // a long run do not fit in memory.
    let mut archive = run.points().archive_records();
    let mut l = Line::new(Some(&keys));
    for r in archive.by_ref() {
        // The sample from the statistics: `Sample::from_json_in` reads the
        // line written here to the same sample (tested).
        out.samples.push(Sample::from_stats(&r.stats));
        l.b.clear();
        l.stats(&r.stats, Some("task_stat"));
        l.b.push(b'\n');
        w.write_all(&l.b).map_err(|e| err(&e))?;
    }
    archive.finish()?;
    let hist = run.points().latency_archive();
    for (name, l) in &hist {
        line(&mut w, &histogram_json(name, "service", &l.service))?;
        if !l.response.is_empty() {
            line(&mut w, &histogram_json(name, "response", &l.response))?;
        }
    }
    for r in run.reports() {
        line(&mut w, &r)?;
        take(&mut out, &r)?;
    }
    for (key, value) in run.checks() {
        let c = json!({ "type": "check", "key": key, "value": value });
        line(&mut w, &c)?;
        take(&mut out, &c)?;
    }
    line(&mut w, end)?;
    take(&mut out, end)?;
    w.flush().map_err(|e| err(&e))?;
    out.diagnosis = crate::history::diagnosis(&rest);
    Ok((path, out))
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
