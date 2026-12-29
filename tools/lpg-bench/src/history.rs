//! The results history and the trend report (TS-30 Benchmark framework,
//! History; rmp #123).
//!
//! As luceneutil's nightly benchmark @ `0617f58` (Apache-2.0, Copyright
//! the luceneutil authors), `src/python/nightlyBench.py`: every run keeps
//! a summary with its commit and machine; `makeGraphs` (`:1322`) draws one
//! chart per measure over time, with error bars (`getOneGraphHTML`
//! `:2207`), and annotates known changes (`src/python/notation.py`
//! `KNOWN_CHANGES`, matched by date at `:1506-1511`). Here:
//!
//! * every `run` and `compare` appends one record per measured build to
//!   `LPG_BENCH_RESULTS_DIR/history.jsonl` ([`run_record`],
//!   [`compare_records`]);
//! * `lpg-bench history <alg>` prints a text trend and writes a static
//!   HTML page whose charts are inline SVG (luceneutil uses Dygraphs from a
//!   network script; this page opens without network access), mean ± sd
//!   per record, annotated from `tools/lpg-bench/known-changes.tsv`
//!   (`date<TAB>commit<TAB>text`; matched by commit prefix, else by date);
//! * `lpg-bench history --check` compares the latest record with the
//!   previous comparable one by the competition statistics
//!   ([`crate::competition::significance`]).
//!
//! A chart holds only records with equal CPU model, governors, file-system
//! type, cargo profile and allowed CPU set (TS-30; the CPU set since rmp
//! #324, so that a record without it is another environment), and of one
//! statistic: a `run` record's
//! figures are mean ± sd over the runs of one process, a `compare`
//! record's over the per-process medians, and the two are never mixed.
//! The other records are listed apart. Each record holds the SHA-256 of
//! the binary that measured it (rmp #324): two builds of one commit can
//! differ by their code layout alone (rmp #321 FINDING 2843: +14 % on
//! lpg's `CreateDatabase` from the link address of one static), so a
//! comparison of two records of one commit from different binaries, or
//! with a binary not recorded, is marked, never silently mixed. Each record also holds the run's
//! #192 cache diagnosis and #193 attribution ([`diagnosis`]), and their
//! per-task figures as diagnosis metrics ([`Metric::DIAGNOSIS`]) that
//! `history --metric` trends.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::compare::Outcome;
use crate::competition::{self, Metric, Moments, ProcessResults};
use crate::probes::Measure;

/// The history file name in `LPG_BENCH_RESULTS_DIR`.
pub const FILE: &str = "history.jsonl";

/// The record format version.
pub const FORMAT: u64 = 1;

/// The statistic of a `run` record.
pub const STAT_RUNS: &str = "mean of the runs in one process";

/// The statistic of a `compare` record.
pub const STAT_PROCESSES: &str = "mean of the per-process medians";

/// The cache diagnosis (rmp #192) and hot spot attribution (rmp #193) of a
/// run, from its results file's `cache`, `cache_sweep` and `attribution`
/// lines: per task its verdict with the rule and figures, the hit ratios,
/// the panel figures (cores used, off-CPU share, IPC, Karp–Flatt fraction,
/// growth exponent with the stated complexity), the knee of each sweep,
/// and the opportunity list. An absent section is stated, not invented.
#[must_use]
pub fn diagnosis(lines: &[Value]) -> Value {
    let find = |t: &str| lines.iter().find(|l| l["type"] == t);
    let cache = find("cache").map_or_else(
        || json!({ "unavailable": "the results file has no cache diagnosis" }),
        |c| json!({ "thresholds": c["thresholds"], "tasks": c["tasks"], "unavailable": c.get("unavailable") }),
    );
    let sweeps: Vec<Value> = lines
        .iter()
        .filter(|l| l["type"] == "cache_sweep")
        .map(|l| json!({ "task": l["task"], "knee_cap": l["knee_cap"], "knee": l["knee"], "points": l["points"] }))
        .collect();
    let attribution = find("attribution").map_or_else(
        || json!({ "unavailable": "the results file has no attribution" }),
        |a| {
            let tasks: Vec<Value> = a["tasks"]
                .as_array()
                .map(|v| {
                    v.iter()
                        .map(|t| {
                            json!({
                                "task": t["task"], "cores_used": t["cores_used"],
                                "off_cpu_share": t["off_cpu_share"], "vcsw": t["vcsw"],
                                "ipc": t["ipc"], "per_record": t["per_record"],
                                "scaling": t["scaling"], "growth": t["growth"],
                                "cache": t["cache"], "phases": t["phases"],
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let opportunities: Vec<Value> = a["opportunities"]
                .as_array()
                .map(|v| {
                    v.iter()
                        .map(|o| json!({ "rank": o["rank"], "task": o["task"], "cost_ns": o["cost_ns"], "facts": o["facts"] }))
                        .collect()
                })
                .unwrap_or_default();
            json!({ "tasks": tasks, "named_growth": a["named_growth"], "opportunities": opportunities })
        },
    );
    json!({ "cache": cache, "cache_sweeps": sweeps, "attribution": attribution })
}

/// Adds the diagnosis figures of `diag` ([`diagnosis`]) to the per-task
/// metrics of a record (`tasks`), one value each (`n` 1, no deviation),
/// so that `history --metric <name>` trends them ([`Metric::DIAGNOSIS`]).
/// A task absent from `tasks` (a sequence, a task without completed runs)
/// gets an entry of its own.
fn merge_diagnosis(tasks: &mut Value, diag: &Value) {
    let Some(map) = tasks.as_object_mut() else {
        return;
    };
    let mut put = |task: &str, m: Metric, v: Option<f64>| {
        let Some(v) = v.filter(|x| x.is_finite()) else {
            return;
        };
        let e = map
            .entry(task.to_owned())
            .or_insert_with(|| json!({ "failed": 0, "shared": false, "metrics": {} }));
        e["metrics"][m.name()] = json!({ "mean": v, "sd": null, "n": 1, "cv_pct": null });
    };
    for t in diag["cache"]["tasks"].as_array().into_iter().flatten() {
        let name = t["task"].as_str().unwrap_or_default();
        put(name, Metric::PoolHitRatio, t["pool_hit_ratio"].as_f64());
        put(name, Metric::OsHitRatio, t["os_hit_ratio"].as_f64());
        put(
            name,
            Metric::EvictionsPerFault,
            t["evictions_per_fault"].as_f64(),
        );
    }
    for sw in diag["cache_sweeps"].as_array().into_iter().flatten() {
        #[allow(clippy::cast_precision_loss)]
        let knee = sw["knee_cap"].as_u64().map(|k| k as f64);
        put(
            &format!("CacheSweep({})", sw["task"].as_str().unwrap_or_default()),
            Metric::KneeCap,
            knee,
        );
    }
    for t in diag["attribution"]["tasks"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let name = t["task"].as_str().unwrap_or_default();
        put(name, Metric::CoresUsed, t["cores_used"].as_f64());
        put(name, Metric::OffCpuShare, t["off_cpu_share"].as_f64());
        put(name, Metric::Ipc, t["ipc"].as_f64());
        let kf = t["scaling"]
            .as_array()
            .and_then(|v| {
                v.iter().max_by(|a, b| {
                    a["p"]
                        .as_f64()
                        .unwrap_or(0.0)
                        .total_cmp(&b["p"].as_f64().unwrap_or(0.0))
                })
            })
            .and_then(|x| x["karp_flatt"].as_f64());
        put(name, Metric::KarpFlatt, kf);
        put(
            name,
            Metric::GrowthExponent,
            t["growth"]["time"]["slope"].as_f64(),
        );
    }
}

/// The identity of a `.alg` text: `murmur3:` and the 64-bit hash of
/// [`crate::seeds::murmur3`] in hexadecimal (an identity, not a security
/// hash).
#[must_use]
pub fn alg_hash(text: &str) -> String {
    format!("murmur3:{:016x}", crate::seeds::murmur3(text.as_bytes()))
}

/// The chart key of an environment record: CPU model, governors,
/// file-system type of the work directory, cargo profile and the CPUs the
/// process may run on (rmp #324).
#[must_use]
pub fn env_key(environment: &Value) -> Value {
    json!({
        "cpu_model": environment["cpu_model"],
        "governors": environment["governors"],
        "fs_type": environment["work_dir_fs"].get("type").cloned()
            .unwrap_or_else(|| environment["work_dir_fs"].clone()),
        "cargo_profile": environment["cargo_profile"],
        "cpus_allowed": environment["cpus_allowed"].get("list").cloned()
            .unwrap_or_else(|| environment["cpus_allowed"].clone()),
    })
}

/// The directory under the results root that keeps the SHA-256 of each
/// binary that ran ([`binary_sha256`]).
pub const BINARY_SUMS_DIR: &str = "binary-sha256";

/// The SHA-256 of the running binary (rmp #324), by `sha256sum`, kept
/// under `root/`[`BINARY_SUMS_DIR`] by the binary's device, inode, size,
/// modification and change times, so that a binary is hashed once (a
/// `lab` binary is about 260 MB: 0.16 s a hash, measured), and a rebuilt
/// or replaced binary, whose times change, is hashed again.
///
/// # Errors
///
/// The binary's path or metadata is unreadable, or `sha256sum` fails.
pub fn binary_sha256(root: &Path) -> Result<String, String> {
    use std::os::unix::fs::MetadataExt as _;
    let exe = std::env::current_exe().map_err(|e| format!("the current executable: {e}"))?;
    let m = std::fs::metadata(&exe).map_err(|e| format!("{}: {e}", exe.display()))?;
    let key = format!(
        "{:x}-{:x}-{}-{}.{:09}-{}.{:09}",
        m.dev(),
        m.ino(),
        m.size(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec()
    );
    let dir = root.join(BINARY_SUMS_DIR);
    let kept = dir.join(&key);
    if let Ok(t) = std::fs::read_to_string(&kept)
        && let Some(sum) = t.split_whitespace().next().filter(|x| x.len() == 64)
    {
        return Ok(sum.to_owned());
    }
    let out = std::process::Command::new("sha256sum")
        .arg(&exe)
        .output()
        .map_err(|e| format!("sha256sum: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "sha256sum {} failed ({})",
            exe.display(),
            out.status
        ));
    }
    let sum = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .filter(|x| x.len() == 64)
        .ok_or("sha256sum printed no sum")?
        .to_owned();
    // Kept with a rename, so that a concurrent run reads a whole sum or
    // none; a failure to keep it only costs the next run a hash.
    let tmp = dir.join(format!("{key}.{}.tmp", std::process::id()));
    if std::fs::create_dir_all(&dir).is_ok()
        && std::fs::write(&tmp, format!("{sum}  {}\n", exe.display())).is_ok()
    {
        let _ = std::fs::rename(&tmp, &kept);
    }
    Ok(sum)
}

/// Why a comparison of two records needs a note on their builds (rmp
/// #324): records of one commit from two different binaries, or with a
/// binary not recorded; `None` for different commits (the code changed)
/// or one binary.
#[must_use]
pub fn cross_build(prev: &Record, latest: &Record) -> Option<String> {
    if prev.commit != latest.commit {
        return None;
    }
    let short = |s: &str| s.get(..12).unwrap_or(s).to_owned();
    match (&prev.binary_sha256, &latest.binary_sha256) {
        (Some(a), Some(b)) if a == b => None,
        (Some(a), Some(b)) => Some(format!(
            "cross-build: commit {} from two binaries (SHA-256 {} and {}): their code layout \
             differs, so a change may be a layout effect, not a change of lpg",
            prev.short_commit(),
            short(a),
            short(b)
        )),
        _ => Some(format!(
            "build unknown: commit {} with the binary's SHA-256 not recorded in {}: the two \
             records may come from different builds, whose code layout can differ",
            prev.short_commit(),
            match (&prev.binary_sha256, &latest.binary_sha256) {
                (None, None) => "either record",
                (None, _) => "the earlier record",
                _ => "the later record",
            }
        )),
    }
}

fn moments_json(m: &Measure<Moments>) -> Value {
    match m {
        Ok(m) => m.json(),
        Err(e) => json!({ "unavailable": e }),
    }
}

/// The per-task figures of one process: per task key, each metric's
/// moments over the completed runs (no run dropped), the failed runs, and
/// the shared mark.
#[must_use]
pub fn run_tasks(p: &ProcessResults) -> Value {
    let keys = competition::keys(&p.samples);
    let mut by: BTreeMap<&str, Vec<&competition::Sample>> = BTreeMap::new();
    let mut failed: BTreeMap<&str, u64> = BTreeMap::new();
    for (s, k) in p.samples.iter().zip(keys.iter()) {
        if s.ok() {
            by.entry(k).or_default().push(s);
        } else {
            *failed.entry(k).or_default() += 1;
            by.entry(k).or_default();
        }
    }
    let mut out = serde_json::Map::new();
    for (k, runs) in by {
        let mut metrics = serde_json::Map::new();
        for m in Metric::ALL {
            let mut xs = Vec::with_capacity(runs.len());
            let mut err = None;
            for s in &runs {
                match &s.metrics[&m] {
                    Ok(x) => xs.push(*x),
                    Err(e) => {
                        err = Some(e.clone());
                        break;
                    }
                }
            }
            let v: Measure<Moments> = match err {
                Some(e) => Err(e),
                None => Moments::of(&xs).ok_or_else(|| "no completed run".to_owned()),
            };
            metrics.insert(m.name().to_owned(), moments_json(&v));
        }
        out.insert(
            k.to_owned(),
            json!({
                "failed": failed.get(k).copied().unwrap_or(0),
                "shared": runs.iter().any(|s| s.shared),
                "metrics": metrics,
            }),
        );
    }
    Value::Object(out)
}

/// The name a record keeps for the `.alg` at `alg_path`: the path below
/// the last `algs` directory (`engine/cache.alg`), so that equal file
/// names in different suite folders never share a chart or a check;
/// the file name when the path has no `algs` directory (a scratch file).
#[must_use]
pub fn alg_name(alg_path: &str) -> String {
    let parts = normal_parts(alg_path);
    match parts.iter().rposition(|p| *p == "algs") {
        Some(i) if i + 1 < parts.len() => parts[i + 1..].join("/"),
        _ => Path::new(alg_path)
            .file_name()
            .map_or_else(|| alg_path.to_owned(), |n| n.to_string_lossy().into_owned()),
    }
}

/// The named components of `path`, without `/`, `.` and `..`.
fn normal_parts(path: &str) -> Vec<&str> {
    Path::new(path)
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(n) => n.to_str(),
            _ => None,
        })
        .collect()
}

/// The name a history line stands for: its `alg`, except for a record
/// written before `alg_name` kept the path below `algs/` (rmp #129),
/// whose `alg` is the bare file name of its `alg_path` (`commit.alg` for
/// `algs/engine/commit.alg`): that one is named [`alg_name`] of its
/// `alg_path`, as a new record of the same file is (rmp #281). Every
/// record this version writes has `alg` equal to that name.
fn record_name(alg: &str, alg_path: &str) -> String {
    if !alg.contains('/') && normal_parts(alg_path).last() == Some(&alg) {
        alg_name(alg_path)
    } else {
        alg.to_owned()
    }
}

/// The algorithm `lpg-bench history <alg>` names, normalised the way
/// `run` names its record ([`alg_name`]; rmp #281):
///
/// * a path through an `algs` directory, or an absolute path, names
///   exactly [`alg_name`] of it (`algs/engine/commit.alg` and
///   `/x/tools/lpg-bench/algs/engine/commit.alg` name
///   `engine/commit.alg`; `/tmp/s/x.alg` names `x.alg`);
/// * another relative path is read as a path below `algs/`
///   (`engine/commit.alg`) or as a scratch file, whose record keeps its
///   file name: it names the record name equal to it, else the one name
///   that ends with `/` and it or equals its file name. A bare file name
///   (`commit.alg`) that matches records of several directories names
///   none: [`AlgQuery::resolve`] refuses it with the candidates.
#[derive(Debug, Clone)]
pub struct AlgQuery {
    arg: String,
    key: String,
    exact: bool,
}

impl AlgQuery {
    /// The query of the command-line argument `arg`.
    #[must_use]
    pub fn new(arg: &str) -> AlgQuery {
        let parts = normal_parts(arg);
        let exact = Path::new(arg).is_absolute() || parts.contains(&"algs");
        let key = if exact {
            alg_name(arg)
        } else {
            parts.join("/")
        };
        AlgQuery {
            arg: arg.to_owned(),
            key,
            exact,
        }
    }

    /// Whether a record named `name` may be of the algorithm: every record
    /// [`AlgQuery::resolve`] can select passes.
    #[must_use]
    pub fn may_be(&self, name: &str) -> bool {
        if self.exact || name == self.key {
            return name == self.key;
        }
        let file = self.key.rsplit('/').next().unwrap_or(&self.key);
        name.strip_suffix(self.key.as_str())
            .is_some_and(|head| head.ends_with('/'))
            || (file != self.key && name == file)
    }

    /// The record name of the algorithm among `names`, the names of the
    /// records that [`AlgQuery::may_be`] passed: the query's own name when
    /// no record matches.
    ///
    /// # Errors
    ///
    /// A bare or partial path that matches several record names; the
    /// error lists them.
    pub fn resolve<'a>(&self, names: impl IntoIterator<Item = &'a str>) -> Result<String, String> {
        let names: BTreeSet<&str> = names.into_iter().filter(|n| self.may_be(n)).collect();
        if self.exact || (self.key.contains('/') && names.contains(self.key.as_str())) {
            return Ok(self.key.clone());
        }
        match names.len() {
            0 => Ok(self.key.clone()),
            1 => Ok(names.first().map(|n| (*n).to_owned()).unwrap_or_default()),
            _ => Err(format!(
                "{:?} matches the history records of {} algorithms: {}; name one by its path below algs/ (for example algs/{})",
                self.arg,
                names.len(),
                names.iter().copied().collect::<Vec<_>>().join(", "),
                names.first().copied().unwrap_or_default()
            )),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn base_record(
    kind: &str,
    stat: &str,
    run_id: &str,
    alg_path: &str,
    alg_text: &str,
    properties: &Value,
    seed: &str,
    environment: &Value,
) -> Value {
    let alg = alg_name(alg_path);
    json!({
        "type": "history",
        "format": FORMAT,
        "kind": kind,
        "stat": stat,
        "run_id": run_id,
        "date": crate::results::utc_iso(crate::results::now_secs()),
        "commit": environment["lpg_commit"],
        "alg": alg,
        "alg_path": alg_path,
        "alg_hash": alg_hash(alg_text),
        "properties": properties,
        "seed": seed,
        "fingerprint": environment,
        "env_key": env_key(environment),
        "warnings": environment["warnings"],
        "binary_sha256": Value::Null,
    })
}

/// The record of a `run` from its results file lines.
///
/// # Errors
///
/// A results file without a `run` line, or a malformed line.
pub fn run_record(lines: &[Value]) -> Result<Value, String> {
    Ok(run_record_of(&ProcessResults::from_lines(lines)?))
}

/// [`run_record`] of the results file at `path`, read one line at a time
/// so that a long run's file is never held whole in memory (long-run step
/// 2: reading the 765 MB file of `ldbc-snb/interactive-mix.alg` whole took
/// the process past its 8 GiB limit, and the completed run was killed).
///
/// # Errors
///
/// As [`run_record`], and an unreadable file.
pub fn run_record_from_file(path: &std::path::Path) -> Result<Value, String> {
    let (p, _) = ProcessResults::from_file(path)?;
    Ok(run_record_of(&p))
}

/// The run record of the results `p` of one process: of its `run`
/// header, its `end` line and its diagnosis. `run` builds it from the
/// results it collected while writing its results file
/// ([`crate::results::write_collecting`], rmp #264), without reading the
/// file again.
#[must_use]
pub fn run_record_of(p: &ProcessResults) -> Value {
    let h = &p.header;
    let mut r = base_record(
        "run",
        STAT_RUNS,
        h["run_id"].as_str().unwrap_or_default(),
        h["alg_path"].as_str().unwrap_or_default(),
        h["alg_text"].as_str().unwrap_or_default(),
        &h["properties"],
        h["seed"].as_str().unwrap_or_default(),
        &h["environment"],
    );
    // rmp #307: the profiler or tracer the run's figures were taken under;
    // such a record is kept out of trends and comparisons.
    if let Some(prof) = h["profiled"].as_str() {
        r["profiled"] = json!(prof);
    }
    let end = (!p.end.is_null()).then_some(&p.end);
    match end.and_then(|e| e["outcome"].as_str()) {
        Some("completed") => {
            r["outcome"] = json!("completed");
            let mut tasks = run_tasks(p);
            let diag = p.diagnosis.clone();
            merge_diagnosis(&mut tasks, &diag);
            r["tasks"] = tasks;
            r["diagnosis"] = diag;
        }
        _ => {
            // No figure of a failed run (Reporting honesty, rule 5).
            r["outcome"] = json!("failed");
            r["error"] = end.map_or_else(
                || json!("the results file has no end line"),
                |e| e["error"].clone(),
            );
            r["tasks"] = json!({});
        }
    }
    r
}

/// The two records of a completed comparison, one per competitor: per
/// task, each metric's moments over the per-process medians.
#[must_use]
pub fn compare_records(o: &Outcome) -> Vec<Value> {
    let r = &o.report;
    let rows = competition::rows(&r.competitors[0], &r.competitors[1]);
    let mut out = Vec::new();
    for (i, c) in r.competitors.iter().enumerate() {
        let (props, env) = &o.sides[i];
        let mut rec = base_record(
            "compare",
            STAT_PROCESSES,
            &r.id,
            &r.alg,
            &o.alg_text,
            &json!(props),
            &crate::seeds::format_seed(o.seed),
            env,
        );
        let mut tasks = serde_json::Map::new();
        for row in &rows {
            let side = if i == 0 {
                &row.baseline
            } else {
                &row.candidate
            };
            let t = tasks.entry(row.key.clone()).or_insert_with(|| {
                let failed: u64 = c
                    .summaries
                    .iter()
                    .filter_map(|s| s.tasks.get(&row.key))
                    .map(|t| t.failed)
                    .sum();
                json!({ "failed": failed, "shared": row.shared, "metrics": {} })
            });
            t["metrics"][row.metric.name()] = match side {
                Ok(s) => s.moments.json(),
                Err(e) => json!({ "unavailable": e }),
            };
        }
        rec["side"] = json!(c.name);
        rec["build"] = c.build.clone();
        // rmp #324: the binary each side's processes ran.
        rec["binary_sha256"] = c.build["binary_sha256"].clone();
        rec["outcome"] = json!("completed");
        // The diagnosis of a competitor is that of its last process
        // iteration: one process's figures, not an aggregate.
        let diag = o.diagnosis[i].clone();
        let mut tasks = Value::Object(tasks);
        if !diag.is_null() {
            merge_diagnosis(&mut tasks, &diag);
        }
        rec["tasks"] = tasks;
        rec["diagnosis"] = if diag.is_null() {
            json!({ "unavailable": "no process iteration completed" })
        } else {
            json!({ "of": "the last process iteration of this competitor", "figures": diag })
        };
        rec["comparison_dir"] = json!(o.dir.display().to_string());
        out.push(rec);
    }
    out
}

/// The record of a failed comparison: no figures (Reporting honesty, rule
/// 5).
#[must_use]
pub fn failed_compare_record(alg_path: &str, alg_text: &str, error: &str) -> Value {
    let mut r = base_record(
        "compare",
        STAT_PROCESSES,
        "",
        alg_path,
        alg_text,
        &json!({}),
        "",
        &json!({}),
    );
    r["outcome"] = json!("failed");
    r["error"] = json!(error);
    r["tasks"] = json!({});
    r
}

/// Appends `records` to `root/history.jsonl`, one line each.
///
/// # Errors
///
/// The file cannot be opened or written.
pub fn append(root: &Path, records: &[Value]) -> Result<PathBuf, String> {
    let path = root.join(FILE);
    let mut text = String::new();
    for r in records {
        text.push_str(&r.to_string());
        text.push('\n');
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("open {}: {e}", path.display()))?;
    f.write_all(text.as_bytes())
        .map_err(|e| format!("append to {}: {e}", path.display()))?;
    Ok(path)
}

/// A history record, read back.
#[derive(Debug, Clone)]
pub struct Record {
    /// `run` or `compare`.
    pub kind: String,
    /// `baseline` or `candidate` for a `compare` record.
    pub side: Option<String>,
    /// The statistic of its figures.
    pub stat: String,
    /// The run or comparison id.
    pub run_id: String,
    /// ISO 8601 UTC.
    pub date: String,
    /// The `lpg` commit (`-dirty` when the tree differed).
    pub commit: String,
    /// The `.alg` name ([`alg_name`]): the stored `alg`, or for a record
    /// written before the path naming, the path below `algs/` of its
    /// `alg_path`.
    pub alg: String,
    /// The `.alg` text identity.
    pub alg_hash: String,
    /// The resolved properties.
    pub properties: BTreeMap<String, String>,
    /// The chart key, as canonical JSON.
    pub env_key: String,
    /// The noise warnings of the run.
    pub warnings: Vec<String>,
    /// `Err(error)` for a failed run or comparison.
    pub outcome: Result<(), String>,
    /// Per task, per metric name.
    pub tasks: BTreeMap<String, BTreeMap<String, Measure<Moments>>>,
    /// Failed runs per task.
    pub failed: BTreeMap<String, u64>,
    /// The profiler or tracer a `run` record's figures were taken under
    /// (`Cpu`: perf, `Heap`: heaptrack, `Io`: strace; rmp #307), whose
    /// overhead is in every figure: such a record is never compared with
    /// another.
    pub profiled: Option<String>,
    /// The SHA-256 of the binary that measured the record (rmp #324),
    /// `None` when not recorded.
    pub binary_sha256: Option<String>,
}

impl Record {
    /// Reads a record.
    ///
    /// # Errors
    ///
    /// Not a history record.
    pub fn from_json(v: &Value) -> Result<Record, String> {
        if v["type"] != "history" {
            return Err("not a history record".to_owned());
        }
        let s = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
        let mut tasks = BTreeMap::new();
        let mut failed = BTreeMap::new();
        if let Some(t) = v["tasks"].as_object() {
            for (k, tv) in t {
                let mut ms = BTreeMap::new();
                if let Some(m) = tv["metrics"].as_object() {
                    for (name, mv) in m {
                        let x = match mv.get("unavailable") {
                            Some(r) => Err(r.as_str().map_or_else(|| r.to_string(), str::to_owned)),
                            None => Moments::from_json(mv),
                        };
                        ms.insert(name.clone(), x);
                    }
                }
                failed.insert(k.clone(), tv["failed"].as_u64().unwrap_or(0));
                tasks.insert(k.clone(), ms);
            }
        }
        Ok(Record {
            kind: s("kind"),
            side: v["side"].as_str().map(str::to_owned),
            stat: s("stat"),
            run_id: s("run_id"),
            date: s("date"),
            commit: v["commit"]
                .as_str()
                .map_or_else(|| v["commit"].to_string(), str::to_owned),
            alg: record_name(&s("alg"), &s("alg_path")),
            alg_hash: s("alg_hash"),
            properties: v["properties"]
                .as_object()
                .map(|m| {
                    m.iter()
                        .map(|(a, b)| {
                            (
                                a.clone(),
                                b.as_str().map_or_else(|| b.to_string(), str::to_owned),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default(),
            env_key: v["env_key"].to_string(),
            warnings: v["warnings"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
            outcome: if v["outcome"] == "completed" {
                Ok(())
            } else {
                Err(v["error"]
                    .as_str()
                    .map_or_else(|| v["error"].to_string(), str::to_owned))
            },
            tasks,
            failed,
            profiled: v["profiled"].as_str().map(str::to_owned),
            binary_sha256: v["binary_sha256"].as_str().map(str::to_owned),
        })
    }

    /// The chart group: statistic, environment and data scale
    /// (`graph.scale`, rmp #211; "unrecorded" for a record written before
    /// the scale existed, whose data may differ from both).
    #[must_use]
    pub fn group(&self) -> (String, String) {
        let scale = self
            .properties
            .get(crate::feeds::scale::PROPERTY)
            .map_or("unrecorded", String::as_str);
        (
            self.stat.clone(),
            format!("{} graph.scale={scale}", self.env_key),
        )
    }

    fn short_commit(&self) -> String {
        let (c, dirty) = match self.commit.strip_suffix("-dirty") {
            Some(c) => (c, "-dirty"),
            None => (self.commit.as_str(), ""),
        };
        format!("{}{dirty}", c.get(..12).unwrap_or(c))
    }

    fn label(&self) -> String {
        match (&self.side, &self.profiled) {
            (Some(s), _) => format!("{} ({} {s})", self.short_commit(), self.kind),
            (None, Some(p)) => format!(
                "{} ({}, profiled: {})",
                self.short_commit(),
                self.kind,
                profiler_text(p)
            ),
            (None, None) => format!("{} ({})", self.short_commit(), self.kind),
        }
    }
}

/// The tool a `profiled` value names (rmp #307).
fn profiler_text(p: &str) -> String {
    match p {
        "Cpu" => "perf record, --profile cpu".to_owned(),
        "Heap" => "heaptrack, --profile heap".to_owned(),
        "Io" => "strace, --trace io".to_owned(),
        o => o.to_owned(),
    }
}

/// The note printed with the profiled records of a trend or check (rmp
/// #307).
pub const PROFILED_NOTE: &str = "figures taken under a profiler or tracer hold its overhead \
     (heaptrack intercepts every allocation, strace stops every traced system call, perf \
     samples): never compared with any other record (rmp #307)";

/// Reads `root/history.jsonl`; a missing file is an empty history.
///
/// # Errors
///
/// A line that is not JSON or not a history record.
pub fn load(root: &Path) -> Result<Vec<Record>, String> {
    load_where(root, |_| true)
}

/// The fields of a history line that decide whether a command keeps it
/// ([`load_where`]), read without building the rest of the line.
#[derive(Debug, Clone, Default)]
pub struct Head {
    /// `type`.
    kind: Value,
    /// `alg`.
    alg: Value,
    /// `alg_path`.
    alg_path: Value,
    /// [`record_name`] of `alg` and `alg_path`.
    name: String,
    /// `outcome`.
    outcome: Value,
    /// `alg_hash`.
    alg_hash: Value,
    /// `stat`.
    stat: Value,
    /// `env_key`.
    env_key: Value,
    /// `properties`.
    properties: Value,
    /// `profiled` (rmp #307).
    profiled: Value,
}

impl Head {
    /// [`Record::group`] of the record.
    #[must_use]
    pub fn group(&self) -> (String, String) {
        let scale = self
            .properties
            .as_object()
            .and_then(|m| m.get(crate::feeds::scale::PROPERTY))
            .map(|b| b.as_str().map_or_else(|| b.to_string(), str::to_owned));
        (
            self.stat.as_str().unwrap_or_default().to_owned(),
            format!(
                "{} graph.scale={}",
                self.env_key,
                scale.as_deref().unwrap_or("unrecorded")
            ),
        )
    }

    /// [`Record::alg_hash`] of the record.
    #[must_use]
    pub fn alg_hash(&self) -> &str {
        self.alg_hash.as_str().unwrap_or_default()
    }

    /// The record's `.alg` name ([`Record::alg`]).
    #[must_use]
    pub fn alg(&self) -> &str {
        &self.name
    }

    /// Whether the record is of a completed run or comparison
    /// ([`Record::outcome`]).
    #[must_use]
    pub fn completed(&self) -> bool {
        self.outcome == "completed"
    }

    /// Whether the record's figures were taken under a profiler or
    /// tracer ([`Record::profiled`], rmp #307).
    #[must_use]
    pub fn profiled(&self) -> bool {
        self.profiled.is_string()
    }
}

impl<'de> serde::Deserialize<'de> for Head {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Head, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Head;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut m: A) -> Result<Head, A::Error> {
                let mut h = Head::default();
                // The last of duplicate keys wins, as in `serde_json::Value`.
                while let Some(k) = m.next_key::<std::borrow::Cow<'de, str>>()? {
                    match k.as_ref() {
                        "type" => h.kind = m.next_value()?,
                        "alg" => h.alg = m.next_value()?,
                        "alg_path" => h.alg_path = m.next_value()?,
                        "outcome" => h.outcome = m.next_value()?,
                        "alg_hash" => h.alg_hash = m.next_value()?,
                        "stat" => h.stat = m.next_value()?,
                        "env_key" => h.env_key = m.next_value()?,
                        "properties" => h.properties = m.next_value()?,
                        "profiled" => h.profiled = m.next_value()?,
                        _ => {
                            m.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                h.name = record_name(
                    h.alg.as_str().unwrap_or_default(),
                    h.alg_path.as_str().unwrap_or_default(),
                );
                Ok(h)
            }
        }
        d.deserialize_map(V)
    }
}

/// Reads the records of `root/history.jsonl` that `keep` selects by their
/// [`Head`], one line at a time (rmp #267: reading the whole file, every
/// line as a `serde_json::Value`, took 712 MB of RSS for a 66.5 MB history
/// of 409 records, rmp #258 FINDING F9). Every line is still checked as
/// [`load`] checks it, with the same errors; only a kept line is read
/// whole. A missing file is an empty history.
///
/// # Errors
///
/// A line that is not JSON or not a history record.
pub fn load_where(root: &Path, mut keep: impl FnMut(&Head) -> bool) -> Result<Vec<Record>, String> {
    let mut out = Vec::new();
    scan(root, |h, line| {
        if keep(h) {
            out.push(Record::from_json(&line()?)?);
        }
        Ok(())
    })?;
    Ok(out)
}

/// The records of the algorithm `history <alg>` names ([`AlgQuery`]),
/// in file order, with its record name; read in one pass, holding only
/// the records [`AlgQuery::may_be`] passes (rmp #281).
///
/// # Errors
///
/// As [`load`], and as [`AlgQuery::resolve`].
pub fn load_alg(root: &Path, arg: &str) -> Result<(String, Vec<Record>), String> {
    let q = AlgQuery::new(arg);
    let mut recs = load_where(root, |h| q.may_be(h.alg()))?;
    let name = q.resolve(recs.iter().map(|r| r.alg.as_str()))?;
    recs.retain(|r| r.alg == name);
    Ok((name, recs))
}

/// The records `history --check` reads ([`check`]): the latest completed
/// record (of the algorithm `alg` names, [`AlgQuery`], when given) and the
/// previous completed one of the same `.alg` name and text, statistic and
/// environment, in file order; found from the [`Head`]s of a first pass,
/// then read whole in a second, so that two records at most are held (rmp
/// #267). [`check`] of them is [`check`] of the whole history.
///
/// # Errors
///
/// As [`load`], and as [`AlgQuery::resolve`].
pub fn load_for_check(root: &Path, alg: Option<&str>) -> Result<Vec<Record>, String> {
    let q = alg.map(AlgQuery::new);
    let mut done: Vec<(usize, Head)> = Vec::new();
    let mut names = BTreeSet::new();
    let mut i = 0usize;
    scan(root, |h, _| {
        if let Some(q) = &q
            && q.may_be(h.alg())
        {
            names.insert(h.alg().to_owned());
        }
        if h.completed() && q.as_ref().is_none_or(|q| q.may_be(h.alg())) {
            done.push((i, h.clone()));
        }
        i += 1;
        Ok(())
    })?;
    if let Some(q) = &q {
        let name = q.resolve(names.iter().map(String::as_str))?;
        done.retain(|(_, h)| h.alg() == name);
    }
    // rmp #307: a profiled record is never compared; the newest completed
    // record, when profiled, is read too, so that [`check`] names it.
    let newest = done.last().filter(|(_, h)| h.profiled()).map(|(k, _)| *k);
    done.retain(|(_, h)| !h.profiled());
    let mut wanted: BTreeSet<usize> = newest.into_iter().collect();
    if let Some((last, latest)) = done.last() {
        let prev = done[..done.len() - 1].iter().rev().find(|(_, h)| {
            h.alg() == latest.alg()
                && h.alg_hash() == latest.alg_hash()
                && h.group() == latest.group()
        });
        wanted.extend(prev.map(|p| p.0).into_iter().chain([*last]));
    }
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    let mut j = 0usize;
    load_where(root, |_| {
        j += 1;
        wanted.contains(&(j - 1))
    })
}

/// Calls `f` on each line of `root/history.jsonl` in order, with its
/// [`Head`] and a reader of the whole line; checks every line as [`load`]
/// does, with its errors naming the line. A missing file has no line.
fn scan(
    root: &Path,
    mut f: impl FnMut(&Head, &dyn Fn() -> Result<Value, String>) -> Result<(), String>,
) -> Result<(), String> {
    use std::io::BufRead as _;
    let path = root.join(FILE);
    if !path.exists() {
        return Ok(());
    }
    let file = std::fs::File::open(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let mut reader = std::io::BufReader::with_capacity(1 << 16, file);
    let mut l = String::new();
    let mut i = 0usize;
    loop {
        l.clear();
        if reader
            .read_line(&mut l)
            .map_err(|e| format!("read {}: {e}", path.display()))?
            == 0
        {
            return Ok(());
        }
        i += 1;
        let text = l.strip_suffix('\n').unwrap_or(&l);
        let text = text.strip_suffix('\r').unwrap_or(text);
        let at = |e: String| format!("{} line {i}: {e}", path.display());
        let whole = || serde_json::from_str::<Value>(text).map_err(|e| e.to_string());
        match serde_json::from_str::<Head>(text) {
            Ok(h) if h.kind == "history" => f(&h, &whole).map_err(at)?,
            Ok(_) => return Err(at("not a history record".to_owned())),
            // Not an object: a JSON error, or not a history record, as
            // `load` reported it.
            Err(_) => {
                let v = whole().map_err(at)?;
                Record::from_json(&v).map_err(at)?;
                // An object is read by `Head`; a non-object is not a record.
                return Err(at("not a history record".to_owned()));
            }
        }
    }
}

/// A known change (`known-changes.tsv`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownChange {
    /// `YYYY-MM-DD`.
    pub date: String,
    /// A commit or its prefix; empty to match by date.
    pub commit: String,
    /// What changed.
    pub text: String,
}

/// Parses `known-changes.tsv`: `date<TAB>commit<TAB>text` per line; `#`
/// lines and blank lines are skipped.
///
/// # Errors
///
/// A line without three tab-separated fields, naming it.
pub fn parse_known_changes(text: &str) -> Result<Vec<KnownChange>, String> {
    let mut out = Vec::new();
    for (i, l) in text.lines().enumerate() {
        if l.trim().is_empty() || l.starts_with('#') {
            continue;
        }
        let mut f = l.splitn(3, '\t');
        let (Some(d), Some(c), Some(t)) = (f.next(), f.next(), f.next()) else {
            return Err(format!(
                "known-changes.tsv line {}: expected date<TAB>commit<TAB>text",
                i + 1
            ));
        };
        out.push(KnownChange {
            date: d.trim().to_owned(),
            commit: c.trim().to_owned(),
            text: t.trim().to_owned(),
        });
    }
    Ok(out)
}

/// The index of the record `k` annotates in `recs`: the first whose commit
/// starts with its commit, else the first whose date starts with its date.
fn annotated(k: &KnownChange, recs: &[&Record]) -> Option<usize> {
    if !k.commit.is_empty()
        && let Some(i) = recs.iter().position(|r| r.commit.starts_with(&k.commit))
    {
        return Some(i);
    }
    recs.iter().position(|r| r.date.starts_with(&k.date))
}

/// Whether task key `key` is selected by `--task`.
fn task_selected(key: &str, task: Option<&str>) -> bool {
    task.is_none_or(|t| {
        key == t || key.starts_with(&format!("{t} ")) || key.starts_with(&format!("{t}["))
    })
}

/// The selection of `history <alg>`.
#[derive(Debug, Clone)]
pub struct Trend<'a> {
    /// The completed records of the main group, in file (date) order.
    pub records: Vec<&'a Record>,
    /// Completed records of the alg in other groups.
    pub apart: Vec<&'a Record>,
    /// Failed records of the alg.
    pub failed: Vec<&'a Record>,
    /// Completed records of the alg whose figures were taken under a
    /// profiler or tracer (rmp #307): listed, never charted or compared.
    pub profiled: Vec<&'a Record>,
    /// The task keys charted.
    pub tasks: Vec<String>,
    /// The metric.
    pub metric: Metric,
}

/// Selects the records of `alg` (an [`alg_name`]): the main group is the
/// latest completed record's.
#[must_use]
pub fn trend<'a>(all: &'a [Record], alg: &str, task: Option<&str>, metric: Metric) -> Trend<'a> {
    let of_alg: Vec<&Record> = all.iter().filter(|r| r.alg == alg).collect();
    let main = of_alg
        .iter()
        .rev()
        .find(|r| r.outcome.is_ok() && r.profiled.is_none())
        .map(|r| r.group());
    let mut t = Trend {
        records: Vec::new(),
        apart: Vec::new(),
        failed: Vec::new(),
        profiled: Vec::new(),
        tasks: Vec::new(),
        metric,
    };
    let mut tasks = BTreeSet::new();
    for r in of_alg {
        if r.outcome.is_err() {
            t.failed.push(r);
        } else if r.profiled.is_some() {
            t.profiled.push(r);
        } else if Some(r.group()) == main {
            tasks.extend(r.tasks.keys().filter(|k| task_selected(k, task)).cloned());
            t.records.push(r);
        } else {
            t.apart.push(r);
        }
    }
    t.tasks = tasks.into_iter().collect();
    t
}

fn figure(r: &Record, task: &str, metric: Metric) -> Measure<Moments> {
    r.tasks
        .get(task)
        .ok_or_else(|| "task absent".to_owned())?
        .get(metric.name())
        .cloned()
        .unwrap_or_else(|| Err("metric absent".to_owned()))
}

fn moments_text(metric: Metric, m: &Moments) -> String {
    format!(
        "{} ± {} ({}, n={})",
        metric.format(m.mean),
        m.sd.map_or_else(|| "n/a".to_owned(), |s| metric.format(s)),
        m.cv_pct()
            .map_or_else(|| "cv n/a".to_owned(), |c| format!("cv {c:.1}%")),
        m.n
    )
}

fn env_text(r: &Record) -> String {
    r.env_key.clone()
}

/// One trend line per record of one task.
fn task_lines(t: &Trend<'_>, task: &str, known: &[KnownChange]) -> Vec<String> {
    let mut out = Vec::new();
    let mut prev: Option<(&Record, Moments)> = None;
    for (i, r) in t.records.iter().enumerate() {
        let mut l = format!("{}  {:<36}", r.date, r.label());
        match figure(r, task, t.metric) {
            Ok(m) => {
                let _ = write!(l, "  {}", moments_text(t.metric, &m));
                if let Some((pr, pm)) = prev {
                    let c = competition::significance(&pm, &m);
                    let _ = write!(
                        l,
                        "  vs previous: {} p {} {}",
                        c.pct_text(),
                        c.p_text(),
                        c.verdict(t.metric)
                    );
                    if pr.alg_hash != r.alg_hash {
                        l.push_str("  [algorithm text changed]");
                    }
                    if let Some(n) = cross_build(pr, r) {
                        let _ = write!(l, "  [{n}]");
                    }
                }
                prev = Some((r, m));
            }
            Err(e) => {
                let _ = write!(l, "  n/a: {e}");
            }
        }
        if let Some(n) = r.failed.get(task).filter(|n| **n > 0) {
            let _ = write!(l, "  [{n} failed/refused/timed-out runs]");
        }
        for (k, kc) in known.iter().enumerate() {
            if annotated(kc, &t.records) == Some(i) {
                let _ = write!(l, "  [{}] {}", k + 1, kc.text);
            }
        }
        out.push(l);
    }
    out
}

/// The profiled records of a trend, listed apart (rmp #307).
fn profiled_lines(s: &mut String, t: &Trend<'_>) {
    if t.profiled.is_empty() {
        return;
    }
    let _ = writeln!(
        s,
        "\nprofiled runs (not charted, not compared): {PROFILED_NOTE}"
    );
    for r in &t.profiled {
        let _ = writeln!(s, "  {} {} ({})", r.date, r.label(), r.run_id);
    }
}

/// The text trend of `history <alg>`.
#[must_use]
pub fn trend_text(t: &Trend<'_>, alg: &str, known: &[KnownChange]) -> String {
    let mut s = String::new();
    let Some(first) = t.records.first() else {
        let _ = writeln!(s, "no completed unprofiled history record of {alg}");
        profiled_lines(&mut s, t);
        for r in &t.failed {
            let _ = writeln!(
                s,
                "FAILED {} {}: {}",
                r.date,
                r.label(),
                r.outcome.as_ref().err().map_or("", String::as_str)
            );
        }
        return s;
    };
    let _ = writeln!(
        s,
        "history of {alg}: {} records; metric {} [{}]; statistic: {}",
        t.records.len(),
        t.metric.name(),
        t.metric.unit(),
        first.stat
    );
    let _ = writeln!(s, "environment: {}", env_text(first));
    for task in &t.tasks {
        let _ = writeln!(s, "\n== {task}");
        for l in task_lines(t, task, known) {
            let _ = writeln!(s, "{l}");
        }
    }
    if !t.apart.is_empty() {
        let _ = writeln!(
            s,
            "\nrecords of other environments or statistics (not charted):"
        );
        for r in &t.apart {
            let _ = writeln!(s, "  {} {}  {}; {}", r.date, r.label(), r.stat, env_text(r));
        }
    }
    profiled_lines(&mut s, t);
    if !t.failed.is_empty() {
        let _ = writeln!(s, "\nfailed runs and comparisons (no figures):");
        for r in &t.failed {
            let _ = writeln!(
                s,
                "  {} {}: {}",
                r.date,
                r.label(),
                r.outcome.as_ref().err().map_or("", String::as_str)
            );
        }
    }
    let unmatched: Vec<String> = known
        .iter()
        .enumerate()
        .filter(|(_, k)| annotated(k, &t.records).is_none())
        .map(|(i, k)| format!("[{}] {} {} {}", i + 1, k.date, k.commit, k.text))
        .collect();
    if !unmatched.is_empty() {
        let _ = writeln!(s, "\nknown changes matching no charted record:");
        for u in unmatched {
            let _ = writeln!(s, "  {u}");
        }
    }
    s
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// One inline SVG chart of a task: mean ± sd per record, with the
/// annotations as numbered vertical lines.
fn svg(t: &Trend<'_>, task: &str, known: &[KnownChange]) -> String {
    const W: f64 = 900.0;
    const H: f64 = 320.0;
    const ML: f64 = 90.0;
    const MR: f64 = 20.0;
    const MT: f64 = 24.0;
    const MB: f64 = 80.0;
    let m = t.metric;
    let pts: Vec<Option<Moments>> = t.records.iter().map(|r| figure(r, task, m).ok()).collect();
    let n = pts.len().max(1);
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    for p in pts.iter().flatten() {
        let sd = p.sd.unwrap_or(0.0);
        lo = lo.min(m.shown(p.mean - sd));
        hi = hi.max(m.shown(p.mean + sd));
    }
    if !lo.is_finite() {
        return "<p>No figure of this metric for this task.</p>".to_owned();
    }
    if hi - lo <= f64::EPSILON * hi.abs().max(1.0) {
        let pad = (hi.abs() * 0.05).max(1e-9);
        lo -= pad;
        hi += pad;
    } else {
        let pad = (hi - lo) * 0.05;
        lo -= pad;
        hi += pad;
    }
    #[allow(clippy::cast_precision_loss)]
    let x = |i: usize| ML + (i as f64 + 0.5) * (W - ML - MR) / n as f64;
    let y = |v: f64| MT + (hi - v) / (hi - lo) * (H - MT - MB);
    let mut s = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{W}\" height=\"{H}\" viewBox=\"0 0 {W} {H}\" role=\"img\" aria-label=\"{}\">\n",
        esc(&format!("{task} {} by record", m.name()))
    );
    let _ = writeln!(
        s,
        "<line x1=\"{ML}\" y1=\"{MT}\" x2=\"{ML}\" y2=\"{}\" stroke=\"#555\"/><line x1=\"{ML}\" y1=\"{0}\" x2=\"{}\" y2=\"{0}\" stroke=\"#555\"/>",
        H - MB,
        W - MR
    );
    for k in 0..=4 {
        let v = lo + (hi - lo) * f64::from(k) / 4.0;
        let yy = y(v);
        let _ = writeln!(
            s,
            "<line x1=\"{}\" y1=\"{yy:.1}\" x2=\"{ML}\" y2=\"{yy:.1}\" stroke=\"#555\"/><text x=\"{}\" y=\"{:.1}\" font-size=\"11\" text-anchor=\"end\">{v:.3}</text>",
            ML - 4.0,
            ML - 6.0,
            yy + 4.0
        );
    }
    let _ = writeln!(
        s,
        "<text x=\"14\" y=\"{:.1}\" font-size=\"12\" transform=\"rotate(-90 14 {0:.1})\" text-anchor=\"middle\">{} [{}]</text>",
        MT + (H - MT - MB) / 2.0,
        m.name(),
        m.unit()
    );
    for (k, kc) in known.iter().enumerate() {
        if let Some(i) = annotated(kc, &t.records) {
            let xx = x(i);
            let _ = writeln!(
                s,
                "<line x1=\"{xx:.1}\" y1=\"{MT}\" x2=\"{xx:.1}\" y2=\"{}\" stroke=\"#b5651d\" stroke-dasharray=\"4 3\"><title>{}</title></line><text x=\"{:.1}\" y=\"{}\" font-size=\"11\" fill=\"#b5651d\">[{}]</text>",
                H - MB,
                esc(&format!(
                    "[{}] {} {} {}",
                    k + 1,
                    kc.date,
                    kc.commit,
                    kc.text
                )),
                xx + 2.0,
                MT - 6.0,
                k + 1
            );
        }
    }
    let mut poly = Vec::new();
    for (i, p) in pts.iter().enumerate() {
        let Some(p) = p else { continue };
        let (xx, ym) = (x(i), y(m.shown(p.mean)));
        poly.push(format!("{xx:.1},{ym:.1}"));
        if let Some(sd) = p.sd {
            let (y0, y1) = (y(m.shown(p.mean - sd)), y(m.shown(p.mean + sd)));
            let _ = writeln!(
                s,
                "<line x1=\"{xx:.1}\" y1=\"{y0:.1}\" x2=\"{xx:.1}\" y2=\"{y1:.1}\" stroke=\"#1f5fa8\"/><line x1=\"{:.1}\" y1=\"{y0:.1}\" x2=\"{:.1}\" y2=\"{y0:.1}\" stroke=\"#1f5fa8\"/><line x1=\"{:.1}\" y1=\"{y1:.1}\" x2=\"{:.1}\" y2=\"{y1:.1}\" stroke=\"#1f5fa8\"/>",
                xx - 4.0,
                xx + 4.0,
                xx - 4.0,
                xx + 4.0
            );
        }
        let r = t.records[i];
        let _ = writeln!(
            s,
            "<circle cx=\"{xx:.1}\" cy=\"{ym:.1}\" r=\"3.5\" fill=\"#1f5fa8\"><title>{}</title></circle>",
            esc(&format!(
                "{} {} {}: {}",
                r.date,
                r.label(),
                r.run_id,
                moments_text(m, p)
            ))
        );
    }
    if poly.len() > 1 {
        let _ = writeln!(
            s,
            "<polyline points=\"{}\" fill=\"none\" stroke=\"#1f5fa8\" stroke-opacity=\"0.5\"/>",
            poly.join(" ")
        );
    }
    let step = n.div_ceil(20).max(1);
    for (i, r) in t.records.iter().enumerate() {
        if i % step != 0 {
            continue;
        }
        let xx = x(i);
        let yy = H - MB + 14.0;
        let _ = writeln!(
            s,
            "<text x=\"{xx:.1}\" y=\"{yy:.1}\" font-size=\"10\" text-anchor=\"end\" transform=\"rotate(-45 {xx:.1} {yy:.1})\">{}</text>",
            esc(&format!(
                "{} {}",
                r.date.get(..10).unwrap_or(&r.date),
                r.short_commit()
            ))
        );
    }
    s.push_str("</svg>\n");
    s
}

/// The static HTML page of `history <alg>`: no script, no network.
#[must_use]
pub fn html(t: &Trend<'_>, alg: &str, known: &[KnownChange]) -> String {
    let mut s = String::from("<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\n");
    let _ = writeln!(
        s,
        "<title>{}</title>\n<style>body{{font-family:sans-serif;margin:1.5em;color:#222}}pre{{background:#f4f4f4;padding:.6em;overflow-x:auto}}h2{{margin-top:2em}}</style></head><body>",
        esc(&format!("lpg-bench history: {alg}"))
    );
    let _ = writeln!(s, "<h1>{}</h1>", esc(&format!("History of {alg}")));
    let Some(first) = t.records.first() else {
        let _ = writeln!(s, "<p>No completed history record of this algorithm.</p>");
        let _ = writeln!(
            s,
            "<pre>{}</pre></body></html>",
            esc(&trend_text(t, alg, known))
        );
        return s;
    };
    let _ = writeln!(
        s,
        "<p>Metric <b>{}</b> [{}]; each point is the mean of a record, each bar ± its standard deviation; statistic: {}. A change is significant only at p ≤ 0.05 (competition statistics); otherwise it is no significant difference.</p>",
        esc(t.metric.name()),
        esc(t.metric.unit()),
        esc(&first.stat)
    );
    let _ = writeln!(
        s,
        "<p>Environment of every chart: <code>{}</code></p>",
        esc(&env_text(first))
    );
    let warnings: BTreeSet<&String> = t.records.iter().flat_map(|r| r.warnings.iter()).collect();
    for w in warnings {
        let _ = writeln!(
            s,
            "<p><b>NOISE</b> (in at least one record): {}</p>",
            esc(w)
        );
    }
    for task in &t.tasks {
        let _ = writeln!(s, "<h2>{}</h2>", esc(task));
        s.push_str(&svg(t, task, known));
        let _ = writeln!(
            s,
            "<pre>{}</pre>",
            esc(&task_lines(t, task, known).join("\n"))
        );
    }
    if !known.is_empty() {
        s.push_str("<h2>Known changes</h2><ol>\n");
        for k in known {
            let _ = writeln!(
                s,
                "<li>{} {} {}{}</li>",
                esc(&k.date),
                esc(&k.commit),
                esc(&k.text),
                if annotated(k, &t.records).is_none() {
                    " (matches no charted record)"
                } else {
                    ""
                }
            );
        }
        s.push_str("</ol>\n");
    }
    if !t.apart.is_empty() {
        s.push_str("<h2>Records of other environments or statistics (not charted)</h2><ul>\n");
        for r in &t.apart {
            let _ = writeln!(
                s,
                "<li>{}</li>",
                esc(&format!(
                    "{} {}: {}; {}",
                    r.date,
                    r.label(),
                    r.stat,
                    env_text(r)
                ))
            );
        }
        s.push_str("</ul>\n");
    }
    if !t.profiled.is_empty() {
        let _ = writeln!(
            s,
            "<h2>Profiled runs (not charted, not compared)</h2><p>{}</p><ul>",
            esc(PROFILED_NOTE)
        );
        for r in &t.profiled {
            let _ = writeln!(
                s,
                "<li>{}</li>",
                esc(&format!("{} {} ({})", r.date, r.label(), r.run_id))
            );
        }
        s.push_str("</ul>\n");
    }
    if !t.failed.is_empty() {
        s.push_str("<h2>Failed runs and comparisons (no figures)</h2><ul>\n");
        for r in &t.failed {
            let _ = writeln!(
                s,
                "<li>{}</li>",
                esc(&format!(
                    "{} {}: {}",
                    r.date,
                    r.label(),
                    r.outcome.as_ref().err().map_or("", String::as_str)
                ))
            );
        }
        s.push_str("</ul>\n");
    }
    s.push_str("</body></html>\n");
    s
}

/// `history --check`: the latest completed record (of `alg` when given)
/// against the previous completed record of the same `.alg` name and text,
/// statistic and environment, by the competition statistics.
#[must_use]
pub fn check(all: &[Record], alg: Option<&str>) -> String {
    let mut s = String::new();
    let mut done: Vec<&Record> = all
        .iter()
        .filter(|r| r.outcome.is_ok() && alg.is_none_or(|a| r.alg == a))
        .collect();
    // rmp #307: the newest record, when profiled, is named and not checked.
    if let Some(p) = done.last().filter(|r| r.profiled.is_some()) {
        let _ = writeln!(
            s,
            "not checked: {} {} {} ({}): {PROFILED_NOTE}",
            p.date,
            p.label(),
            p.alg,
            p.run_id
        );
    }
    done.retain(|r| r.profiled.is_none());
    let Some(latest) = done.last() else {
        s.push_str("no completed unprofiled history record to check\n");
        return s;
    };
    let prev = done[..done.len() - 1].iter().rev().find(|r| {
        r.alg == latest.alg && r.alg_hash == latest.alg_hash && r.group() == latest.group()
    });
    let _ = writeln!(
        s,
        "latest: {} {} {} ({})",
        latest.date,
        latest.label(),
        latest.alg,
        latest.run_id
    );
    let Some(prev) = prev else {
        let _ = writeln!(
            s,
            "no previous record of {} with the same algorithm text, statistic and environment: nothing to compare",
            latest.alg
        );
        return s;
    };
    let _ = writeln!(
        s,
        "previous: {} {} ({})",
        prev.date,
        prev.label(),
        prev.run_id
    );
    let _ = writeln!(
        s,
        "statistic: {}; environment: {}",
        latest.stat,
        env_text(latest)
    );
    let keys: BTreeSet<&String> = latest
        .properties
        .keys()
        .chain(prev.properties.keys())
        .collect();
    for k in keys {
        let (a, b) = (prev.properties.get(k), latest.properties.get(k));
        if a != b {
            let _ = writeln!(
                s,
                "CONDITION: property {k} differs: {} -> {}",
                a.map_or("unset", String::as_str),
                b.map_or("unset", String::as_str)
            );
        }
    }
    if let Some(n) = cross_build(prev, latest) {
        let _ = writeln!(s, "CONDITION: {n} (rmp #324)");
    }
    for (label, r) in [("previous", prev), ("latest", latest)] {
        for w in &r.warnings {
            let _ = writeln!(s, "NOISE ({label}): {w}");
        }
    }
    let mut significant = Vec::new();
    let (mut same, mut untested, mut unavailable) = (0, 0, Vec::new());
    let tasks: BTreeSet<&String> = latest.tasks.keys().chain(prev.tasks.keys()).collect();
    for task in tasks {
        let (Some(a), Some(b)) = (prev.tasks.get(task), latest.tasks.get(task)) else {
            let _ = writeln!(
                s,
                "task {task}: in the {} record only",
                if prev.tasks.contains_key(task) {
                    "previous"
                } else {
                    "latest"
                }
            );
            continue;
        };
        for m in Metric::ALL {
            match (a.get(m.name()), b.get(m.name())) {
                (Some(Ok(x)), Some(Ok(y))) => {
                    let c = competition::significance(x, y);
                    if c.significant {
                        significant.push(format!(
                            "{}: {task} {} {} -> {} {} (p {})",
                            c.verdict(m),
                            m.name(),
                            moments_text(m, x),
                            moments_text(m, y),
                            c.pct_text(),
                            c.p_text()
                        ));
                    } else if c.tested.is_ok() {
                        same += 1;
                    } else {
                        untested += 1;
                    }
                }
                (x, y) => {
                    let why = |v: Option<&Measure<Moments>>| match v {
                        Some(Err(e)) => e.clone(),
                        None => "absent".to_owned(),
                        Some(Ok(_)) => "available".to_owned(),
                    };
                    unavailable.push(format!(
                        "{task} {}: previous {}; latest {}",
                        m.name(),
                        why(x),
                        why(y)
                    ));
                }
            }
        }
    }
    let _ = writeln!(
        s,
        "\nsignificant changes (p <= 0.05; regressions and improvements alike):"
    );
    if significant.is_empty() {
        let _ = writeln!(s, "  none");
    }
    for l in &significant {
        let _ = writeln!(s, "  {l}");
    }
    let _ = writeln!(
        s,
        "no significant difference: {same} figure(s); not tested (luceneutil's conditions): {untested} figure(s)"
    );
    if !unavailable.is_empty() {
        let _ = writeln!(s, "unavailable figures:");
        for u in unavailable {
            let _ = writeln!(s, "  {u}");
        }
    }
    s
}
