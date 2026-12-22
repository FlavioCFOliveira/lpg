//! rmp #123: two runs append two records that `history` prints in order;
//! the offline HTML page with error bars and annotations; environments
//! never share a chart; `history --check` on a planted slower record and
//! an equal one; the cache diagnosis and attribution figures recorded and
//! trended (coordinator request, rmp #123/#192/#193).

use std::path::Path;
use std::process::Command;

use lpg_bench::competition::Metric;
use lpg_bench::history::{self, KnownChange, Record};
use serde_json::{Value, json};

use crate::support::{self, Scratch, bin};

fn record(run: &str, date: &str, commit: &str, cpu: &str, mean: f64, sd: f64, n: u64) -> Value {
    json!({
        "type": "history", "format": 1, "kind": "run", "stat": history::STAT_RUNS,
        "run_id": run, "date": date, "commit": commit, "alg": "t.alg", "alg_path": "t.alg",
        "alg_hash": history::alg_hash("x"), "properties": {}, "seed": "1",
        "env_key": {"cpu_model": cpu, "governors": ["performance"], "fs_type": "ext4", "cargo_profile": {}},
        "warnings": [], "outcome": "completed",
        "tasks": {"Q": {"failed": 0, "shared": false, "metrics": {
            "time_ns": {"mean": mean, "sd": sd, "n": n, "cv_pct": null}}}},
    })
}

fn load(recs: &[Value]) -> Vec<Record> {
    let dir = Scratch::results("hist-load");
    history::append(dir.path(), recs).unwrap();
    history::load(dir.path()).unwrap()
}

/// Two runs append two records; `history <alg>` prints them in the order
/// they ran (file order; DECISION 1605: commit topology is not read, so
/// file order is commit order only when the runs follow the commits).
#[test]
fn two_runs_two_records_in_order() {
    let work = Scratch::ram("b123-runs");
    let results = Scratch::results("b123-runs");
    let alg = results.path().join("hist.alg");
    std::fs::write(
        &alg,
        "log.step=0\nwarmup.sec=0\n{ \"W\" Wait(0.002) } : 5\n",
    )
    .unwrap();
    let mut ids = Vec::new();
    for seed in ["0x1", "0x2"] {
        let out = Command::new(env!("CARGO_BIN_EXE_lpg-bench"))
            .args(["run", alg.to_str().unwrap()])
            .env("LPG_BENCH_WORK_DIR", work.path())
            .env("LPG_BENCH_RESULTS_DIR", results.path())
            .env("LPG_BENCH_SEED", seed)
            .output()
            .unwrap();
        let o = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(out.status.success(), "{o}");
        ids.push(
            o.lines()
                .find_map(|l| l.strip_prefix("run id: "))
                .unwrap()
                .split(';')
                .next()
                .unwrap()
                .to_owned(),
        );
    }
    let recs = history::load(results.path()).unwrap();
    assert_eq!(recs.len(), 2);
    assert_eq!(
        recs.iter().map(|r| r.run_id.clone()).collect::<Vec<_>>(),
        ids
    );
    let out = Command::new(env!("CARGO_BIN_EXE_lpg-bench"))
        .args(["history", "hist.alg"])
        .env("LPG_BENCH_RESULTS_DIR", results.path())
        .output()
        .unwrap();
    let o = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "{o}");
    let w = o.split("W_5").nth(1).unwrap_or(&o);
    let (a, b) = (
        w.find(&ids[0][..15]).unwrap_or(usize::MAX),
        w.find(&ids[1][..15]).unwrap_or(usize::MAX),
    );
    assert!(o.contains("2 records"), "{o}");
    assert!(a <= b, "{o}");
    let page = o.lines().find_map(|l| l.strip_prefix("page: ")).unwrap();
    assert!(Path::new(page.trim()).is_file());
}

/// The HTML page: one chart per task, error bars, annotations, and no
/// network access (no script, link, image or remote reference).
#[test]
fn html_is_offline_with_error_bars_and_annotations() {
    let recs = load(&[
        record(
            "r1",
            "2026-12-01T10:00:00Z",
            "aaaa111",
            "CPU",
            100.0,
            5.0,
            10,
        ),
        record(
            "r2",
            "2026-12-02T10:00:00Z",
            "bbbb222",
            "CPU",
            120.0,
            4.0,
            10,
        ),
    ]);
    let known = vec![KnownChange {
        date: "2026-12-02".into(),
        commit: "bbbb".into(),
        text: "planted change".into(),
    }];
    let t = history::trend(&recs, "t.alg", None, Metric::Time);
    let h = history::html(&t, "t.alg", &known);
    assert_eq!(h.matches("<svg").count(), 1, "one chart for the one task");
    assert!(h.contains("planted change"), "annotation text");
    assert!(h.contains("stroke-dasharray"), "the annotation line");
    // Error bars: a vertical line per point from mean − sd to mean + sd.
    assert_eq!(
        h.matches("stroke=\"#1f5fa8\"/>").count(),
        6,
        "3 strokes per error bar, 2 points: {h}"
    );
    for bad in [
        "<script",
        "<link",
        "<img",
        "src=",
        "href=\"http",
        "@import",
        "url(",
    ] {
        assert!(!h.contains(bad), "{bad} in the page");
    }
    let text = history::trend_text(&t, "t.alg", &known);
    assert!(
        text.contains("REGRESSION") && text.contains("[1] planted change"),
        "{text}"
    );
}

/// Records from different environments never share a chart.
#[test]
fn environments_never_share_a_chart() {
    let recs = load(&[
        record("a1", "2026-12-01T10:00:00Z", "c1", "CPU-A", 100.0, 5.0, 10),
        record("b1", "2026-12-02T10:00:00Z", "c2", "CPU-B", 50.0, 5.0, 10),
        record("a2", "2026-12-03T10:00:00Z", "c3", "CPU-A", 101.0, 5.0, 10),
    ]);
    let t = history::trend(&recs, "t.alg", None, Metric::Time);
    assert_eq!(
        t.records
            .iter()
            .map(|r| r.run_id.as_str())
            .collect::<Vec<_>>(),
        vec!["a1", "a2"]
    );
    assert_eq!(
        t.apart
            .iter()
            .map(|r| r.run_id.as_str())
            .collect::<Vec<_>>(),
        vec!["b1"]
    );
    let h = history::html(&t, "t.alg", &[]);
    assert!(h.contains("not charted") && h.contains("CPU-B"), "{h}");
    // `--check` never compares across environments.
    let c = history::check(&recs[..2], None);
    assert!(c.contains("nothing to compare"), "{c}");
}

/// `history --check` flags a planted slower record as significant and an
/// equal one as not.
#[test]
fn check_flags_slower_not_equal() {
    let prev = record("p", "2026-12-01T10:00:00Z", "c1", "CPU", 100.0, 1.0, 10);
    let slower = load(&[
        prev.clone(),
        record("s", "2026-12-02T10:00:00Z", "c2", "CPU", 110.0, 1.0, 10),
    ]);
    let c = history::check(&slower, None);
    assert!(c.contains("REGRESSION (higher cost): Q time_ns"), "{c}");
    let equal = load(&[
        prev,
        record("e", "2026-12-02T10:00:00Z", "c2", "CPU", 100.0, 1.0, 10),
    ]);
    let c = history::check(&equal, None);
    assert!(
        c.contains("significant changes (p <= 0.05; regressions and improvements alike):\n  none"),
        "{c}"
    );
    assert!(c.contains("no significant difference: 1 figure(s)"), "{c}");
}

/// The cache diagnosis and attribution of a run are in its history record
/// (verdicts with rule and figures, hit ratios, panel figures, the
/// opportunity list) and trended by `history --metric`.
#[test]
fn diagnosis_is_recorded_and_trended() {
    let work = Scratch::ram("b123-diag");
    let text = support::synthetic(2_000, 4_000)
        + "CreateDatabase\nBulkImport\n{ \"Scan\" ScanLabel(label=N) } : 3\nCloseDatabase\n";
    let r = bin("diag", &text, work.path(), &[], &[]);
    assert!(r.ok, "{}", r.all());
    let recs = history::load(r.results.path()).unwrap();
    assert_eq!(recs.len(), 1);
    let raw = std::fs::read_to_string(r.results.path().join(history::FILE)).unwrap();
    let v: Value = serde_json::from_str(raw.lines().next().unwrap()).unwrap();
    assert!(v.get("not_recorded").is_none(), "{v}");
    let d = &v["diagnosis"];
    let scan = d["cache"]["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task"] == "Scan_3")
        .unwrap();
    assert!(
        scan["verdict"].is_string() && scan["rule"].as_str().unwrap().contains("cache.hit.low"),
        "{scan}"
    );
    assert!(scan["figures"].as_str().unwrap().contains("hits"), "{scan}");
    assert!(scan["pool_hit_ratio"].is_number(), "{scan}");
    let a = d["attribution"]["tasks"].as_array().unwrap();
    assert!(
        a.iter()
            .any(|t| t["task"] == "BulkImport" && t["cores_used"].is_number())
    );
    assert!(
        !d["attribution"]["opportunities"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    // Trended: the figures are per-task metrics of the record.
    let rec = &recs[0];
    let m = &rec.tasks["Scan_3"];
    assert!(
        m["pool_hit_ratio"].is_ok() && m["cores_used"].is_ok(),
        "{m:?}"
    );
    let out = Command::new(env!("CARGO_BIN_EXE_lpg-bench"))
        .args(["history", "diag.alg", "--metric", "pool_hit_ratio"])
        .env("LPG_BENCH_RESULTS_DIR", r.results.path())
        .output()
        .unwrap();
    let o = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && o.contains("metric pool_hit_ratio [ratio]"),
        "{o}"
    );
}

/// The run record built while reading the results file one line at a time
/// equals the one built from the whole file: the binary now appends the
/// streamed one, so that a long run's file is never held whole in memory
/// (long-run step 2: `ldbc-snb/interactive-mix.alg` wrote a 765 MB file,
/// and reading it whole took the process past its 8 GiB limit).
#[test]
fn streamed_run_record_equals_the_whole_file_one() {
    let work = Scratch::ram("b123-stream");
    let text = support::synthetic(2_000, 4_000)
        + "CreateDatabase\nBulkImport\n{ \"Scan\" ScanLabel(label=N) } : 3\nCacheSweep(Scan_3)\nCloseDatabase\n";
    let started = now();
    let r = bin("stream", &text, work.path(), &[], &[]);
    let ran = now();
    assert!(r.ok, "{}", r.all());
    let mut files = Vec::new();
    for e in std::fs::read_dir(r.results.path()).unwrap() {
        let p = e.unwrap().path().join("results.jsonl");
        if p.is_file() {
            files.push(p);
        }
    }
    assert_eq!(files.len(), 1, "{files:?}");
    let whole = history::run_record(&lpg_bench::results::read(&files[0]).unwrap()).unwrap();
    let streamed = history::run_record_from_file(&files[0]).unwrap();
    let built = now();
    // Each record is dated when it is built (rmp #282: a second boundary
    // between two builds made equal records differ): the date is checked
    // against the moments around its build, the rest compared without it.
    for d in [&whole["date"], &streamed["date"]] {
        assert!(dated_within(d, &ran, &built), "{d} not in [{ran}, {built}]");
    }
    assert_eq!(undated(&whole), undated(&streamed));
    assert_eq!(streamed["outcome"], "completed");
    assert!(
        streamed["diagnosis"]["cache_sweeps"]
            .as_array()
            .is_some_and(|s| !s.is_empty()),
        "{streamed}"
    );
    // The record the binary appended is that record.
    let raw = std::fs::read_to_string(r.results.path().join(history::FILE)).unwrap();
    let appended: Value = serde_json::from_str(raw.lines().next().unwrap()).unwrap();
    assert!(
        dated_within(&appended["date"], &started, &ran),
        "{} not in [{started}, {ran}]",
        appended["date"]
    );
    // rmp #324: the binary adds its SHA-256 when it appends the record.
    assert!(
        appended["binary_sha256"]
            .as_str()
            .is_some_and(|h| h.len() == 64 && h.bytes().all(|c| c.is_ascii_hexdigit())),
        "{appended}"
    );
    let mut appended = appended;
    appended["binary_sha256"] = Value::Null;
    assert_eq!(undated(&appended), undated(&streamed));
    // The comparison holds across a forced second boundary: the same
    // record dated one second later is equal without its date.
    let mut later = streamed.clone();
    later["date"] = json!("2026-12-21T23:59:59Z");
    let mut next = streamed;
    next["date"] = json!("2026-12-22T00:00:00Z");
    assert_ne!(later, next);
    assert_eq!(undated(&later), undated(&next));
}

/// The UTC date stamp of now, as history records hold it.
fn now() -> String {
    lpg_bench::results::utc_iso(lpg_bench::results::now_secs())
}

/// Whether `d` is a record date stamp in `[from, to]` (ISO 8601 UTC
/// stamps of one format order as text).
fn dated_within(d: &Value, from: &str, to: &str) -> bool {
    d.as_str()
        .is_some_and(|d| d.len() == from.len() && from <= d && d <= to)
}

/// `v` without its `date`.
fn undated(v: &Value) -> Value {
    let mut v = v.clone();
    if let Some(m) = v.as_object_mut() {
        m.remove("date");
    }
    v
}

/// Equal file names in different suite folders keep different names, so
/// their records never share a chart or a check (rmp #129 NOTE 2122).
#[test]
fn equal_file_names_in_different_suites_are_apart() {
    assert_eq!(
        history::alg_name("algs/engine/cache.alg"),
        "engine/cache.alg"
    );
    assert_eq!(
        history::alg_name("/x/tools/lpg-bench/algs/ldbc-snb/cache.alg"),
        "ldbc-snb/cache.alg"
    );
    assert_eq!(history::alg_name("./algs/micro/wal.alg"), "micro/wal.alg");
    assert_eq!(history::alg_name("/tmp/scratch/x157.alg"), "x157.alg");
    assert_eq!(history::alg_name("t.alg"), "t.alg");
    let mut a = record("r1", "2026-12-19T00:00:00Z", "c1", "cpu", 10.0, 1.0, 20);
    let mut b = record("r2", "2026-12-19T01:00:00Z", "c2", "cpu", 20.0, 1.0, 20);
    a["alg"] = json!(history::alg_name("algs/engine/cache.alg"));
    b["alg"] = json!(history::alg_name("algs/ldbc-snb/cache.alg"));
    let recs = load(&[a, b]);
    let t = history::trend(&recs, "engine/cache.alg", None, Metric::Time);
    assert_eq!(
        t.records.len() + t.apart.len(),
        1,
        "one record of engine/cache.alg"
    );
    assert_eq!(t.records[0].run_id, "r1");
}
