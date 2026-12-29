//! Reads the results files of the comparison and reports them side by side.
//!
//! No time of a wrong result is reported. A query is *verified* in a
//! database when each of its operations succeeded there in every iteration
//! and gave the result that every other database of the report gave. When
//! the databases differ, nothing tells which one is right, so the query has
//! no time for any of them. The totals of a phase hold every operation, so
//! they need every query verified; `--skip` makes a run without the others.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use serde_json::Value as J;

use super::plan::STAGES;
use crate::competition::{ALPHA, Moments, significance};
use crate::stats::Distribution;

/// What is kept of a sample.
#[derive(Debug, Clone)]
struct Sample {
    iteration: u64,
    phase: String,
    op: u64,
    query: String,
    ns: u64,
    rows: u64,
    ok: bool,
    digest: Option<String>,
    text: String,
    error: String,
}

/// The results of one database.
#[derive(Debug, Clone)]
pub struct Run {
    header: J,
    load: Option<J>,
    starts: Vec<J>,
    phases: Vec<J>,
    samples: Vec<Sample>,
    end: J,
}

/// A difference whose cause is known (`compare3/known-differences.json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Known {
    workload: String,
    query: String,
    database: String,
    cause: String,
}

/// Reads the known differences.
///
/// # Errors
///
/// A malformed file.
pub fn known_differences() -> Result<Vec<Known>, String> {
    parse_known(include_str!("../../compare3/known-differences.json"))
}

fn parse_known(text: &str) -> Result<Vec<Known>, String> {
    let what = "compare3/known-differences.json";
    let v: J = serde_json::from_str(text).map_err(|e| format!("{what}: {e}"))?;
    v.as_array()
        .ok_or_else(|| format!("{what} is not a list"))?
        .iter()
        .map(|k| {
            let s = |f: &str| {
                k[f].as_str()
                    .filter(|t| !t.is_empty())
                    .map(str::to_owned)
                    .ok_or_else(|| format!("{what}: {k} has no {f}"))
            };
            Ok(Known {
                workload: s("workload")?,
                query: s("query")?,
                database: s("database")?,
                cause: s("cause")?,
            })
        })
        .collect()
}

fn str_of<'a>(v: &'a J, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

impl Run {
    /// Reads a results file.
    ///
    /// # Errors
    ///
    /// A file that is malformed, or of a run that did not end.
    pub fn read(path: &Path) -> Result<Run, String> {
        Run::from_lines(super::json_lines(path)?).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn from_lines(lines: Vec<J>) -> Result<Run, String> {
        let mut header = None;
        let mut end = None;
        let mut run = Run {
            header: J::Null,
            load: None,
            starts: Vec::new(),
            phases: Vec::new(),
            samples: Vec::new(),
            end: J::Null,
        };
        for l in lines {
            let n = |k: &str| l[k].as_u64().unwrap_or(0);
            match str_of(&l, "type") {
                "header" if l["format"] == 1 => header = Some(l),
                "load" => run.load = Some(l),
                "start" => run.starts.push(l),
                "phase" => run.phases.push(l),
                "end" => end = Some(l),
                "sample" => run.samples.push(Sample {
                    iteration: n("iteration"),
                    phase: str_of(&l, "phase").to_owned(),
                    op: n("op"),
                    query: str_of(&l, "query").to_owned(),
                    ns: n("ns"),
                    rows: n("rows"),
                    ok: l["outcome"] == "ok",
                    digest: l["digest"].as_str().map(str::to_owned),
                    text: str_of(&l, "text").to_owned(),
                    error: if l["error"].is_null() {
                        str_of(&l, "outcome").to_owned()
                    } else {
                        str_of(&l, "error").to_owned()
                    },
                }),
                t => return Err(format!("a line of the unknown type {t:?}")),
            }
        }
        run.header = header.ok_or("no header of format 1")?;
        run.end = end.ok_or("the run did not end; its figures are not reported")?;
        Ok(run)
    }

    fn database(&self) -> &str {
        str_of(&self.header, "database")
    }

    fn workload(&self) -> &str {
        str_of(&self.header, "workload")
    }

    /// The names of the queries of its plan, in order.
    fn queries(&self) -> Vec<&str> {
        self.header["queries"]
            .as_array()
            .map(|a| a.iter().map(|q| str_of(q, "name")).collect())
            .unwrap_or_default()
    }

    /// The first problem of each query in this database alone: no text, an
    /// operation that failed, was wrong or was skipped, or a result that
    /// changed between iterations on the unchanged graph.
    fn problems(&self) -> BTreeMap<&str, String> {
        let mut out = BTreeMap::new();
        for q in self.header["queries"].as_array().into_iter().flatten() {
            if let Some(why) = q["missing"].as_str() {
                out.insert(str_of(q, "name"), format!("not expressible: {why}"));
            }
        }
        let mut seen: BTreeMap<u64, &str> = BTreeMap::new();
        for s in &self.samples {
            if !s.ok {
                out.entry(&s.query).or_insert_with(|| {
                    let mut e = s.error.replace('\n', " ");
                    if e.len() > 300 {
                        e = e.chars().take(300).chain(['…']).collect();
                    }
                    format!("failed in phase {}: {e}", s.phase)
                });
            }
            if let Some(d) = s.digest.as_deref().filter(|_| s.phase == "check")
                && *seen.entry(s.op).or_insert(d) != d
            {
                out.entry(&s.query)
                    .or_insert_with(|| "its result changed between iterations".to_owned());
            }
        }
        out
    }

    /// Values of `f` over the phases `name`, one per iteration.
    fn per_iteration(&self, name: &str, f: impl Fn(&J, f64) -> Option<f64>) -> Vec<f64> {
        self.phases
            .iter()
            .filter(|p| str_of(p, "phase") == name)
            .filter_map(|p| {
                let done = self
                    .samples
                    .iter()
                    .filter(|s| {
                        s.ok && s.phase == name && Some(s.iteration) == p["iteration"].as_u64()
                    })
                    .count();
                f(p, real(done as u64))
            })
            .collect()
    }

    /// The names of the timed phases, in order.
    fn timed(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for p in &self.phases {
            let n = str_of(p, "phase");
            if !matches!(n, "counts" | "check" | "recheck") && !out.contains(&n) {
                out.push(n);
            }
        }
        out
    }

    /// The latencies of `query` in `phase`; by iteration.
    fn latencies(&self, query: &str, phase: &str) -> BTreeMap<u64, Distribution> {
        let mut out: BTreeMap<u64, Distribution> = BTreeMap::new();
        for s in &self.samples {
            if s.ok && s.query == query && s.phase == phase {
                out.entry(s.iteration).or_default().record(s.ns);
            }
        }
        out
    }
}

#[allow(clippy::cast_precision_loss)]
fn real(n: u64) -> f64 {
    n as f64
}

/// A growing counter of a phase per operation.
fn per_op(p: &J, keys: &[&str], ops: f64) -> Option<f64> {
    let mut sum = 0.0;
    for k in keys {
        sum += p["used"][k].as_f64().or_else(|| p[k].as_f64())?;
    }
    (ops > 0.0).then(|| sum / ops)
}

/// Mean and coefficient of variation.
fn spread(v: &[f64]) -> String {
    match Moments::of(v) {
        None => "n/a".to_owned(),
        Some(m) => match m.cv_pct() {
            Some(cv) => format!("{} ±{cv:.1}%", short(m.mean)),
            None => short(m.mean),
        },
    }
}

/// Three significant digits or the integer.
fn short(v: f64) -> String {
    let a = v.abs();
    if a >= 100.0 || v == 0.0 {
        format!("{v:.0}")
    } else if a >= 10.0 {
        format!("{v:.1}")
    } else if a >= 1.0 {
        format!("{v:.2}")
    } else {
        format!("{v:.3}")
    }
}

fn micros(ns: u64) -> String {
    short(real(ns) / 1000.0)
}

/// A finished report.
#[derive(Debug)]
pub struct Report {
    /// The text.
    pub text: String,
    /// The queries, as `database query`, whose failure or difference has no
    /// known cause.
    pub unexplained: Vec<String>,
}

/// What a report says of one workload's queries.
struct Verdicts<'a> {
    /// Problems by database and query.
    problems: Vec<BTreeMap<&'a str, String>>,
    /// Queries on which the databases differ.
    differ: BTreeSet<&'a str>,
}

impl Verdicts<'_> {
    fn verified(&self, run: usize, query: &str) -> bool {
        !self.differ.contains(query) && !self.problems[run].contains_key(query)
    }
}

/// The databases that gave each result, and a sample of it.
type Given<'a> = BTreeMap<&'a str, (Vec<&'a str>, &'a Sample)>;

fn verdicts<'a>(runs: &'a [&'a Run], text: &mut String) -> Verdicts<'a> {
    let problems: Vec<_> = runs.iter().map(|r| r.problems()).collect();
    // By the state of the graph (0 before the writes, n after write iteration
    // n - 1) and operation: each result and the databases that gave it.
    let mut results: BTreeMap<(u64, u64, &str), Given> = BTreeMap::new();
    for (r, p) in runs.iter().zip(&problems) {
        for s in &r.samples {
            let state = match (s.phase.as_str(), s.iteration) {
                ("check", 0) => 0,
                ("recheck", i) => i + 1,
                _ => continue,
            };
            if p.contains_key(s.query.as_str()) {
                continue;
            }
            if let Some(d) = &s.digest {
                results
                    .entry((state, s.op, s.query.as_str()))
                    .or_default()
                    .entry(d.as_str())
                    .or_insert_with(|| (Vec::new(), s))
                    .0
                    .push(r.database());
            }
        }
    }
    let mut differ = BTreeSet::new();
    let mut empty: BTreeMap<&str, (u64, u64)> = BTreeMap::new();
    for ((state, op, query), by) in &results {
        let e = empty.entry(*query).or_default();
        e.1 += 1;
        e.0 += u64::from(by.values().all(|(_, s)| s.rows == 0));
        if by.len() > 1 && differ.insert(*query) {
            let _ = writeln!(
                text,
                "DIFFERENT RESULT: {query}, operation {op}{}:",
                if *state == 0 { "" } else { ", after writes" }
            );
            let mut texts: Vec<_> = by
                .values()
                .map(|(d, s)| (d.join(", "), s, s.text.lines()))
                .collect();
            // The first row that differs is worth more than the first row.
            let mut row = 0;
            let at = loop {
                let of: Vec<Option<&str>> = texts.iter_mut().map(|t| t.2.next()).collect();
                if of.iter().any(|l| *l != of[0]) || of.iter().all(Option::is_none) {
                    break of;
                }
                row += 1;
            };
            for ((who, s, _), line) in texts.iter().zip(at) {
                let line: String = line.unwrap_or("(no such row)").chars().take(300).collect();
                let _ = writeln!(text, "  {who}: {} rows; row {}: {line}", s.rows, row + 1);
            }
        }
    }
    for (query, (none, all)) in empty {
        if none > 0 {
            let _ = writeln!(
                text,
                "empty results: {query}: {none} of {all} parameter sets return no row"
            );
        }
    }
    Verdicts { problems, differ }
}

fn header(runs: &[&Run], out: &mut String) {
    let h = &runs[0].header;
    let _ = writeln!(
        out,
        "\n======== {} on {}\nplan {}\nsettings {}\nindexes {}",
        str_of(h, "workload"),
        h["source"].as_str().unwrap_or("the generated data"),
        str_of(h, "plan"),
        h["settings"],
        h["indexes"],
    );
    for n in h["notes"].as_array().into_iter().flatten() {
        let _ = writeln!(out, "note: {}", n.as_str().unwrap_or_default());
    }
    for r in runs {
        let h = &r.header;
        let client = r.starts.first().map_or(&J::Null, |s| &s["client"]);
        let _ = writeln!(
            out,
            "{}: {}\n  version {} {client}\n  {}",
            r.database(),
            str_of(h, "run"),
            h["version"],
            h["guarantees"],
        );
        for w in h["environment"]["warnings"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let _ = writeln!(out, "  NOISE: {}", w.as_str().unwrap_or_default());
        }
        if let Some(l) = &r.load {
            let bytes = l["stored_bytes"].as_u64().unwrap_or(0);
            let cache = h["settings"]["cache_bytes"].as_u64().unwrap_or(0);
            let ratio = if bytes == 0 || r.database() == "memgraph" {
                "cache not applicable: all data in memory".to_owned()
            } else {
                format!("cache {:.1}% of it", 100.0 * real(cache) / real(bytes))
            };
            let _ = writeln!(
                out,
                "  load {} s {}\n  stored {:.1} MiB after the load ({ratio}), {:.1} MiB at the end",
                short(l["report"]["total_s"].as_f64().unwrap_or(0.0)),
                l["report"]["seconds"],
                real(bytes) / 1_048_576.0,
                real(r.end["stored_bytes"].as_u64().unwrap_or(0)) / 1_048_576.0,
            );
        }
    }
}

/// Throughput and resources of each timed phase.
fn totals(runs: &[&Run], v: &Verdicts<'_>, out: &mut String) {
    let _ = writeln!(
        out,
        "\nper phase: mean over the iterations ± coefficient of variation; CPU of the server and of \
         the client, bytes read and written by the server and written to its device, each per \
         operation; peak memory of the server since its start\n{:<14} {:<7} {:>15} {:>15} {:>15} \
         {:>13} {:>13} {:>13} {:>9}",
        "database",
        "phase",
        "op/s",
        "server us/op",
        "client us/op",
        "read B/op",
        "write B/op",
        "device B/op",
        "peak MiB"
    );
    for (i, r) in runs.iter().enumerate() {
        for phase in r.timed() {
            let held: Vec<&str> = r
                .samples
                .iter()
                .filter(|s| s.phase == phase && !v.verified(i, &s.query))
                .map(|s| s.query.as_str())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            // A query that never ran here is not in the totals, which then
            // are of fewer operations than the plan has.
            let missing: Vec<&str> = r
                .queries()
                .into_iter()
                .filter(|q| {
                    r.header["queries"].as_array().is_some_and(|a| {
                        a.iter()
                            .any(|x| str_of(x, "name") == *q && !x["missing"].is_null())
                    })
                })
                .collect();
            if !held.is_empty()
                || (!missing.is_empty() && phase != "writes" && !STAGES.contains(&phase))
            {
                let _ = writeln!(
                    out,
                    "{:<14} {phase:<7} withheld: no verified result for {}; run without them \
                     (--skip)",
                    r.database(),
                    held.into_iter()
                        .chain(missing)
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                continue;
            }
            let of = |keys: &'static [&'static str]| {
                spread(&r.per_iteration(phase, |p, n| per_op(p, keys, n)))
            };
            let rate = r.per_iteration(phase, |p, n| Some(n * 1e9 / p["elapsed_ns"].as_f64()?));
            let peak = r.per_iteration(phase, |p, _| {
                Some(p["used"]["memory_peak_bytes"].as_f64()? / 1_048_576.0)
            });
            let _ = writeln!(
                out,
                "{:<14} {phase:<7} {:>15} {:>15} {:>15} {:>13} {:>13} {:>13} {:>9}",
                r.database(),
                spread(&rate),
                of(&["cpu_user_us", "cpu_system_us"]),
                of(&["client_user_us", "client_system_us"]),
                of(&["read_bytes"]),
                of(&["write_bytes"]),
                of(&["device_write_bytes"]),
                short(peak.iter().copied().fold(0.0, f64::max)),
            );
        }
    }
}

/// Latency percentiles of every query and phase.
fn latencies(runs: &[&Run], v: &Verdicts<'_>, out: &mut String) {
    let _ = writeln!(
        out,
        "\nper query: microseconds from the request to the last record, over all iterations; \
         spread: coefficient of variation of the iterations' medians\n{:<9} {:<7} {:<14} {:>7} \
         {:>10} {:>10} {:>10} {:>10} {:>8}",
        "query", "phase", "database", "n", "p50", "p90", "p99", "max", "spread"
    );
    for query in runs[0].queries() {
        let mut phases = vec!["check"];
        phases.extend(runs[0].timed());
        for phase in phases {
            for (i, r) in runs.iter().enumerate() {
                let by = r.latencies(query, phase);
                if by.is_empty() || !v.verified(i, query) {
                    continue;
                }
                let mut all = Distribution::default();
                by.values().for_each(|d| all.merge(d));
                let medians: Vec<f64> = by.values().map(|d| real(d.percentile(0.5))).collect();
                let cv = Moments::of(&medians)
                    .and_then(|m| m.cv_pct())
                    .map_or("n/a".to_owned(), |c| format!("{c:.1}%"));
                let _ = writeln!(
                    out,
                    "{query:<9} {:<7} {:<14} {:>7} {:>10} {:>10} {:>10} {:>10} {cv:>8}",
                    // The first executions after a cold start.
                    if phase == "check" { "first" } else { phase },
                    r.database(),
                    all.len(),
                    micros(all.percentile(0.5)),
                    micros(all.percentile(0.9)),
                    micros(all.percentile(0.99)),
                    micros(all.max()),
                );
            }
        }
    }
}

/// The even iterations of each database against the odd ones: both are the
/// same program on the same data, so a significant difference is noise.
fn a_a(runs: &[&Run], v: &Verdicts<'_>, out: &mut String) {
    let _ = writeln!(
        out,
        "\nA/A: even against odd iterations of the same database"
    );
    for (i, r) in runs.iter().enumerate() {
        let n = r.header["settings"]["iterations"].as_u64().unwrap_or(0);
        if n < 4 || n % 2 == 1 {
            let _ = writeln!(
                out,
                "{}: not tested: an even number of 4 or more iterations is needed, not {n}",
                r.database()
            );
            continue;
        }
        let test = |values: &[f64]| {
            let half = |odd: usize| {
                let of: Vec<f64> = values.iter().copied().skip(odd).step_by(2).collect();
                Moments::of(&of)
            };
            let (a, b) = (half(0)?, half(1)?);
            Some(significance(&a, &b))
        };
        for phase in r.timed() {
            let _ = write!(out, "{:<14} {phase:<7}", r.database());
            let rate = r.per_iteration(phase, |p, n| Some(n * 1e9 / p["elapsed_ns"].as_f64()?));
            let cpu = r.per_iteration(phase, |p, n| {
                per_op(p, &["cpu_user_us", "cpu_system_us"], n)
            });
            for (what, values) in [("op/s", rate), ("server CPU", cpu)] {
                match test(&values) {
                    Some(c) => {
                        let _ = write!(out, " {what} {} (p {:.3});", c.pct_text(), c.p);
                    }
                    None => {
                        let _ = write!(out, " {what} n/a;");
                    }
                }
            }
            let mut tested = 0;
            let mut different = Vec::new();
            for query in r.queries() {
                let medians: Vec<f64> = r
                    .latencies(query, phase)
                    .values()
                    .map(|d| real(d.percentile(0.5)))
                    .collect();
                if medians.len() as u64 != n || !v.verified(i, query) {
                    continue;
                }
                tested += 1;
                if let Some(c) = test(&medians).filter(|c| c.significant) {
                    different.push(format!("{query} {}", c.pct_text()));
                }
            }
            let _ = writeln!(
                out,
                " p50 of {} of {tested} queries differs at p ≤ {ALPHA}{}{}",
                different.len(),
                if different.is_empty() { "" } else { ": " },
                different.join(", ")
            );
        }
    }
}

/// Reports `runs`: those of a workload together, and what the driver costs.
///
/// # Errors
///
/// Runs of one workload that did not do the same: another plan or other
/// settings; or two runs of one database.
pub fn report(runs: &[Run], known: &[Known]) -> Result<Report, String> {
    let mut by: BTreeMap<&str, Vec<&Run>> = BTreeMap::new();
    for r in runs {
        by.entry(r.workload()).or_default().push(r);
    }
    let driver = by.remove("driver");
    let mut text = String::new();
    let mut unexplained = Vec::new();
    for (workload, runs) in &by {
        for r in &runs[1..] {
            for key in ["plan", "settings", "source"] {
                if r.header[key] != runs[0].header[key] {
                    return Err(format!(
                        "{} and {} differ in {key}: {} and {}; they cannot be compared",
                        str_of(&runs[0].header, "run"),
                        str_of(&r.header, "run"),
                        runs[0].header[key],
                        r.header[key]
                    ));
                }
            }
        }
        let names: BTreeSet<&str> = runs.iter().map(|r| r.database()).collect();
        if names.len() != runs.len() {
            return Err(format!("two runs of {workload} are of the same database"));
        }
        header(runs, &mut text);
        let _ = writeln!(text, "\nresults");
        let v = verdicts(runs, &mut text);
        let mut explain = |database: &str, query: &str, what: &str, text: &mut String| {
            let cause = known
                .iter()
                .find(|k| k.workload == *workload && k.query == query && k.database == database);
            let _ = match cause {
                Some(k) => writeln!(text, "{database} {query}: {what}; cause: {}", k.cause),
                None => {
                    unexplained.push(format!("{database} {query}"));
                    writeln!(text, "{database} {query}: {what}; NO KNOWN CAUSE")
                }
            };
        };
        for (r, problems) in runs.iter().zip(&v.problems) {
            for (query, what) in problems {
                // A query without a text is a stated gap of the language.
                if what.starts_with("not expressible") {
                    let _ = writeln!(text, "{} {query}: {what}", r.database());
                } else {
                    explain(r.database(), query, what, &mut text);
                }
            }
        }
        for query in &v.differ {
            // One entry for one of the databases explains the difference.
            let of = known
                .iter()
                .find(|k| {
                    k.workload == *workload
                        && k.query == *query
                        && names.contains(&k.database.as_str())
                })
                .map_or("all", |k| k.database.as_str());
            explain(
                of,
                query,
                "the databases differ; no time is reported",
                &mut text,
            );
        }
        let queries = runs[0].queries();
        for (i, r) in runs.iter().enumerate() {
            let n = queries.iter().filter(|q| v.verified(i, q)).count();
            let _ = writeln!(
                text,
                "{}: {n} of {} queries verified{}",
                r.database(),
                queries.len(),
                if runs.len() == 1 {
                    " by its own checks only: no other database is in this report"
                } else {
                    ""
                }
            );
        }
        totals(runs, &v, &mut text);
        latencies(runs, &v, &mut text);
        a_a(runs, &v, &mut text);
    }
    match driver.as_deref() {
        Some([r]) => {
            let _ = writeln!(
                text,
                "\n======== cost of the driver: the same client against a server that answers \
                 canned records (query: records x fields); it is part of every latency above \
                 except lpg-inprocess"
            );
            let runs = [*r];
            let v = verdicts(&runs, &mut text);
            for (query, what) in &v.problems[0] {
                unexplained.push(format!("driver {query}"));
                let _ = writeln!(text, "{query}: {what}");
            }
            totals(&runs, &v, &mut text);
            latencies(&runs, &v, &mut text);
        }
        Some(_) => return Err("more than one run of the workload driver".to_owned()),
        None => {
            let _ = writeln!(
                text,
                "\ncost of the driver: not measured in these runs (--workload driver)"
            );
        }
    }
    Ok(Report { text, unexplained })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A run of two queries, `A` (operation 2) and `B` (3), four iterations.
    fn lines(database: &str, plan: &str, a: &str) -> Vec<J> {
        let mut out = vec![json!({
            "type": "header", "format": 1, "run": format!("run-{database}"),
            "workload": "micro", "database": database, "plan": plan, "source": "layout",
            "settings": {"iterations": 4, "cache_bytes": 1024}, "version": {}, "guarantees": {},
            "indexes": [], "notes": ["a note"], "environment": {"warnings": []},
            "queries": [{"name": "A", "text": "a"}, {"name": "B", "text": "b"}],
        })];
        for i in 0..4 {
            for (phase, ns) in [("check", 9000), ("c1", 1000)] {
                out.push(json!({
                    "type": "phase", "phase": phase, "iteration": i, "elapsed_ns": 4000 + i,
                    "client_user_us": 2, "client_system_us": 2,
                    "used": {"cpu_user_us": 6, "cpu_system_us": 2, "read_bytes": 0,
                             "write_bytes": {"unavailable": "x"}, "memory_peak_bytes": 1 << 20},
                }));
                for (op, query, text) in [(2, "A", a), (3, "B", "i1")] {
                    let mut s = json!({
                        "type": "sample", "phase": phase, "iteration": i, "op": op,
                        "query": query, "ns": ns * op, "rows": 1, "outcome": "ok",
                    });
                    if phase == "check" {
                        s["digest"] = text.into();
                        s["text"] = text.into();
                    }
                    out.push(s);
                }
            }
        }
        out.push(json!({"type": "end", "stored_bytes": 1}));
        out
    }

    fn run(database: &str, a: &str) -> Run {
        Run::from_lines(lines(database, "p", a)).unwrap()
    }

    #[test]
    fn equal_results_are_reported() {
        let r = report(&[run("lpg", "i1\ni2"), run("neo4j", "i1\ni2")], &[]).unwrap();
        assert!(r.unexplained.is_empty(), "{}", r.text);
        for part in [
            "lpg: 2 of 2 queries verified",
            "neo4j: 2 of 2 queries verified",
            // Operation 3 took 3 us.
            "B         c1      neo4j                4       3.00",
            "A/A",
            "p50 of 0 of 2 queries",
            "cost of the driver: not measured",
        ] {
            assert!(r.text.contains(part), "{part}\n{}", r.text);
        }
        assert!(!r.text.contains("withheld"));
    }

    /// AC 2: the time of a result that differs is in no table, and the
    /// difference fails the report unless its cause is known.
    #[test]
    fn a_difference_withholds_the_times() {
        let runs = [run("lpg", "i1\ni2"), run("memgraph", "i1\ni3")];
        let r = report(&runs, &[]).unwrap();
        assert_eq!(r.unexplained, ["all A"]);
        assert!(r.text.contains("DIFFERENT RESULT: A, operation 2"));
        assert!(r.text.contains("memgraph: 1 rows; row 2: i3"), "{}", r.text);
        assert!(!r.text.lines().any(|l| l.starts_with("A   ")));
        assert!(r.text.contains("withheld: no verified result for A"));
        assert!(r.text.lines().any(|l| l.starts_with("B   ")));
        let known = parse_known(
            r#"[{"workload":"micro","query":"A","database":"memgraph","cause":"rounding"}]"#,
        )
        .unwrap();
        let r = report(&runs, &known).unwrap();
        assert!(r.unexplained.is_empty());
        assert!(r.text.contains("cause: rounding"));
        assert!(!r.text.lines().any(|l| l.starts_with("A   ")));
        assert!(parse_known(r#"[{"workload":"micro"}]"#).is_err());
    }

    /// A query that fails in one database keeps its times in the others.
    #[test]
    fn a_failure_withholds_the_time_of_its_database() {
        let mut bad = lines("memgraph", "p", "i1");
        for l in &mut bad {
            if l["query"] == "A" {
                l["outcome"] = "failed".into();
                l["error"] = "unsupported".into();
                l["digest"] = J::Null;
            }
        }
        let runs = [run("lpg", "i1"), Run::from_lines(bad).unwrap()];
        let r = report(&runs, &[]).unwrap();
        assert_eq!(r.unexplained, ["memgraph A"]);
        let of: Vec<&str> = r.text.lines().filter(|l| l.starts_with("A   ")).collect();
        assert!(
            !of.is_empty() && of.iter().all(|l| l.contains("lpg")),
            "{of:?}"
        );
    }

    /// Results after the writes are compared too, each iteration by itself.
    #[test]
    fn a_difference_after_the_writes_counts() {
        let with = |database: &str, after: [&str; 2]| {
            let mut l = lines(database, "p", "i1");
            for (i, text) in after.iter().enumerate() {
                let sample = json!({
                    "type": "sample", "phase": "recheck", "iteration": i, "op": 2, "query": "A",
                    "ns": 1, "rows": 1, "outcome": "ok", "digest": text, "text": text,
                });
                l.insert(1, sample);
            }
            Run::from_lines(l).unwrap()
        };
        let lpg = with("lpg", ["i5", "i6"]);
        let r = report(&[lpg.clone(), with("neo4j", ["i5", "i6"])], &[]).unwrap();
        assert!(r.unexplained.is_empty(), "{}", r.text);
        let r = report(&[lpg, with("neo4j", ["i5", "i7"])], &[]).unwrap();
        assert_eq!(r.unexplained, ["all A"]);
        assert!(r.text.contains("operation 2, after writes"), "{}", r.text);
    }

    #[test]
    fn a_changing_result_is_a_problem() {
        let mut l = lines("lpg", "p", "i1");
        let last = l
            .iter()
            .rposition(|l| l["query"] == "A" && l["phase"] == "check");
        l[last.unwrap()]["digest"] = "other".into();
        let r = report(&[Run::from_lines(l).unwrap()], &[]).unwrap();
        assert_eq!(r.unexplained, ["lpg A"]);
        assert!(r.text.contains("changed between iterations"));
    }

    #[test]
    fn only_equal_and_complete_runs_are_compared() {
        let other = Run::from_lines(lines("neo4j", "q", "i1")).unwrap();
        assert!(report(&[run("lpg", "i1"), other], &[]).is_err());
        assert!(report(&[run("lpg", "i1"), run("lpg", "i1")], &[]).is_err());
        let mut cut = lines("lpg", "p", "i1");
        cut.pop();
        assert!(Run::from_lines(cut).is_err());
    }

    #[test]
    fn the_known_differences_are_well_formed() {
        known_differences().unwrap();
    }
}
