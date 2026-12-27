//! rmp #264: the run's results and history record built in one pass
//! while the results file is written, and the compact task-run lines
//! (constant unavailability reasons once in the run header, zero storage
//! kinds left out) that every reader reads to the same figures and
//! reasons. rmp #267: `history` reads its file one line at a time and
//! keeps only the records the command needs, with `load`'s errors.

use std::collections::BTreeSet;

use lpg_bench::competition::{
    self, CheckSet, Competitor, InProcess, Metric, ProbeFloor, ProcessResults, Report, Sample,
};
use lpg_bench::history;
use lpg_bench::task::Registry;
use lpg_bench::{Benchmark, results};
use serde_json::{Value, json};

use crate::support::{self, Scratch};

/// A small real run: a database created, loaded and scanned,
/// with a cache sweep (diagnosis lines) and the report tasks.
fn bench(work: &std::path::Path) -> (Benchmark, String) {
    let text = support::synthetic(2_000, 4_000)
        + "CreateDatabase\nBulkImport\n{ \"Scan\" ScanLabel(label=N) } : 4\n\
           CacheSweep(Scan_4)\nCloseDatabase\nRepSumByName\n";
    let mut b = Benchmark::from_text(
        &text,
        &[],
        &Registry::builtin(),
        support::opts_in(0x264, work),
    )
    .unwrap();
    b.execute().unwrap();
    (b, text)
}

/// The run line as `lpg-bench run` writes it (`src/main.rs`).
fn header(b: &Benchmark, text: &str) -> Value {
    let run = b.run_data();
    json!({
        "type": "run", "run_id": "c2-onepass", "alg_path": "algs/engine/c2.alg",
        "alg_text": text, "properties": run.config().resolved(), "seed": "0x264",
        "environment": run.environment().json(), "calibration": run.calibration().json(),
        "reasons": results::reasons_json(run),
    })
}

/// `v` without its date, through the JSON text the history file holds
/// (a float of the in-memory header reads back as the file's).
fn as_stored(v: &Value) -> Value {
    let mut v: Value = serde_json::from_str(&v.to_string()).unwrap();
    v["date"] = Value::Null;
    v
}

/// A comparison report of `p` against itself, as `compare` builds it.
fn report_text(p: &ProcessResults) -> String {
    let c = |name: &str| Competitor {
        name: name.to_owned(),
        spec: "x".to_owned(),
        build: json!({}),
        sets: Vec::new(),
        params: InProcess::DEFAULT,
        summaries: vec![competition::summarize(&p.samples, &InProcess::DEFAULT); 3],
        warnings: p.warnings().into_iter().collect(),
        tmpfs: p.tmpfs(),
        commits: BTreeSet::from([p.commit()]),
        probes: vec![ProbeFloor::of(&p.header, &p.end); 3],
    };
    let checks = |side: &str| CheckSet {
        side: side.to_owned(),
        iteration: 1,
        unordered: p.unordered,
        checks: p.checks.clone(),
    };
    Report {
        id: "c2".to_owned(),
        alg: "c2.alg".to_owned(),
        done: 3,
        iterations: 3,
        static_seed: "0x1".to_owned(),
        seeds: Vec::new(),
        cold: false,
        sets: Vec::new(),
        competitors: [c("baseline"), c("candidate")],
        verification: competition::verify(&[checks("baseline"), checks("candidate")]).unwrap(),
    }
    .text()
}

/// The results and the history record built while the file is written
/// equal those read back from the file; so do the comparison report and
/// the history trend built from them. Every compact task-run line expands
/// to the full form exactly, and reads to the same sample.
#[test]
fn one_pass_equals_the_file() {
    let work = Scratch::ram("c2-onepass");
    let dir = Scratch::results("c2-onepass");
    let (b, text) = bench(work.path());
    let header = header(&b, &text);
    let end = json!({ "type": "end", "outcome": "completed", "records": 1,
        "framework_between_runs": b.run_data().framework_runs().json() });
    let (path, one) = results::write_collecting(dir.path(), b.run_data(), &header, &end).unwrap();
    let (file, _) = ProcessResults::from_file(&path).unwrap();

    assert!(one.samples.len() > 5, "{}", one.samples.len());
    assert_eq!(one.samples, file.samples);
    assert_eq!(one.checks, file.checks);
    assert!(!one.checks.is_empty());
    assert_eq!(as_stored(&one.diagnosis), as_stored(&file.diagnosis));
    assert!(
        one.diagnosis["cache_sweeps"]
            .as_array()
            .is_some_and(|s| !s.is_empty()),
        "{}",
        one.diagnosis
    );
    assert_eq!(as_stored(&one.end), as_stored(&file.end));

    // The history record and the reports built from it.
    let r1 = history::run_record_of(&one);
    let mut r2 = history::run_record_from_file(&path).unwrap();
    // rmp #329: each record is dated when it is built (`base_record`, the
    // clock's second), so the two differ when the clock crosses a second
    // between them. r2's date is checked to be a date of the same form no
    // earlier than r1's, then compared from one source, r1's.
    let (d1, d2) = (r1["date"].as_str().unwrap(), r2["date"].as_str().unwrap());
    assert!(
        d1.len() == "2026-12-22T00:00:00Z".len() && d2.len() == d1.len() && d2 >= d1,
        "{d1} {d2}"
    );
    r2["date"] = r1["date"].clone();
    assert_eq!(r1["outcome"], "completed");
    assert_eq!(as_stored(&r1), as_stored(&r2));
    assert_eq!(report_text(&one), report_text(&file));
    let hdir = Scratch::results("c2-onepass-hist");
    let trend = |r: &Value| {
        let _ = std::fs::remove_file(hdir.path().join(history::FILE));
        history::append(hdir.path(), &[r.clone(), r.clone()]).unwrap();
        let recs = history::load(hdir.path()).unwrap();
        let mut s = String::new();
        for m in Metric::ALL {
            let t = history::trend(&recs, "engine/c2.alg", None, m);
            s += &history::trend_text(&t, "engine/c2.alg", &[]);
        }
        s + &history::check(&recs, None)
    };
    let (t1, t2) = (trend(&r1), trend(&r2));
    assert!(t1.contains("history of engine/c2.alg"), "{t1}");
    assert_eq!(t1, t2);

    // Compact lines: each expands to the full line of its run, and reads
    // to the sample of the full line.
    let lines = results::read(&path).unwrap();
    let compact: Vec<&Value> = lines.iter().filter(|l| l["type"] == "task_stat").collect();
    let mut archive = b.run_data().points().archive_records();
    let mut refs = 0;
    let mut left_out = 0;
    for (c, rec) in compact.iter().zip(archive.by_ref()) {
        let mut full = results::stats_json(&rec.stats);
        full["type"] = json!("task_stat");
        let full: Value = serde_json::from_str(&full.to_string()).unwrap();
        refs += c.to_string().matches("unavailable_ref").count();
        left_out += 5 - c["resources"]["storage"]["kinds"]
            .as_object()
            .map_or(5, serde_json::Map::len);
        let sample = Sample::from_json(&full).unwrap();
        assert_eq!(Sample::from_json_in(c, &header).unwrap(), sample);
        assert_eq!(Sample::from_stats(&rec.stats), sample);
        let mut x = (*c).clone();
        results::expand(&mut x, &header);
        assert_eq!(x, full);
        assert!(c.to_string().len() < full.to_string().len());
    }
    archive.finish().unwrap();
    assert!(refs > 0 && left_out > 0, "{refs} {left_out}");
    // The constant reasons are in the header once, not in the lines.
    let frees = lpg_bench::probes::alloc::FREES_UNAVAILABLE;
    assert!(lines[0].to_string().contains(frees));
    assert!(!compact.iter().any(|c| c.to_string().contains(frees)));
}

/// A results file written before rmp #264 (no `reasons`, every reason
/// inline, every storage kind) reads unchanged; a reference the header
/// does not hold reads as unavailable with a reason saying so.
#[test]
fn full_lines_read_unchanged_and_unknown_references_say_so() {
    let kinds: serde_json::Map<String, Value> = ["data", "wal", "control", "spill", "other"]
        .iter()
        .map(|k| {
            (
                (*k).to_owned(),
                json!({"reads": 1, "read_bytes": 10, "writes": 0, "write_bytes": 0, "sync_data": 0}),
            )
        })
        .collect();
    let full = json!({
        "type": "task_stat", "name": "T", "run": 1, "start_ns": 0, "elapsed_ns": 5,
        "outcome": "ok", "shared": false,
        "resources": {
            "cpu": {"user_us": 1, "sys_us": 2},
            "alloc": {"bytes": 3, "count": 4, "peak_above_start_bytes": {"unavailable": "why"}},
            "storage": {"kinds": kinds, "sync_dir": 1},
        },
    });
    let old_header = json!({"type": "run"});
    let mut x = full.clone();
    results::expand(&mut x, &old_header);
    assert_eq!(x, full);
    let s = Sample::from_json_in(&full, &old_header).unwrap();
    assert_eq!(s, Sample::from_json(&full).unwrap());
    assert_eq!(s.metrics[&Metric::ReadBytes], Ok(50.0));
    assert_eq!(s.metrics[&Metric::HeapPeak], Err("why".to_owned()));

    let mut c = full.clone();
    c["resources"]["alloc"]["peak_above_start_bytes"] = json!({"unavailable_ref": "nope"});
    let s = Sample::from_json_in(&c, &json!({"type": "run", "reasons": {"x": "y"}})).unwrap();
    let why = s.metrics[&Metric::HeapPeak].clone().unwrap_err();
    assert!(
        why.contains("\"nope\" is not in the run header's reasons"),
        "{why}"
    );
    results::expand(&mut c, &json!({"type": "run", "reasons": {}}));
    assert_eq!(
        c["resources"]["alloc"]["peak_above_start_bytes"]["unavailable"],
        json!(why)
    );
}

fn rec(alg: &str, outcome: &str, run: &str) -> Value {
    json!({
        "type": "history", "format": 1, "kind": "run", "stat": history::STAT_RUNS,
        "run_id": run, "date": "2026-12-21T00:00:00Z", "commit": "c", "alg": alg,
        "alg_hash": history::alg_hash(alg), "properties": {}, "env_key": {},
        "warnings": [], "outcome": outcome, "error": "e",
        "tasks": {"Q": {"failed": 0, "metrics": {"time_ns": {"mean": 1.0, "sd": 0.1, "n": 3, "cv_pct": null}}}},
    })
}

/// `load_where` keeps the records its filter selects, as `load` and a
/// filter would; a duplicate key counts by its last value, as in
/// `serde_json::Value`; the errors of `load` are kept, naming the line.
#[test]
fn streamed_history_selection_and_errors() {
    let dir = Scratch::results("c2-hist-load");
    let mut recs = vec![
        rec("a.alg", "completed", "1"),
        rec("b.alg", "completed", "2"),
        rec("a.alg", "failed", "3"),
        rec("b.alg", "failed", "4"),
    ];
    recs.push(rec("a.alg", "completed", "5"));
    history::append(dir.path(), &recs).unwrap();
    // A line whose `alg` is given twice: the last one counts.
    let path = dir.path().join(history::FILE);
    let mut text = std::fs::read_to_string(&path).unwrap();
    text.push_str(&format!(
        "{}\n",
        rec("a.alg", "completed", "6")
            .to_string()
            .replacen('{', "{\"alg\":\"b.alg\",", 1)
    ));
    std::fs::write(&path, &text).unwrap();
    let all = history::load(dir.path()).unwrap();
    assert_eq!(all.len(), 6);
    let ids = |v: &[history::Record]| v.iter().map(|r| r.run_id.clone()).collect::<Vec<_>>();
    let a = history::load_where(dir.path(), |h| h.alg() == "a.alg").unwrap();
    assert_eq!(ids(&a), ["1", "3", "5", "6"]);
    let done = history::load_where(dir.path(), history::Head::completed).unwrap();
    assert_eq!(ids(&done), ["1", "2", "5", "6"]);
    let kept: Vec<_> = all.iter().filter(|r| r.alg == "a.alg").collect();
    assert_eq!(
        format!("{:?}", a),
        format!("{:?}", kept.into_iter().cloned().collect::<Vec<_>>())
    );

    // The errors `load` gave when it read the whole file.
    for (bad, why) in [
        ("{\"type\":\"run\"}", "not a history record"),
        ("[1,2]", "not a history record"),
        ("{\"type\":\"history\",", "EOF while parsing"),
        ("", "EOF while parsing"),
    ] {
        std::fs::write(&path, format!("{text}{bad}\n{}\n", recs[0])).unwrap();
        let line = format!("{} line 7: ", path.display());
        for e in [
            history::load(dir.path()).unwrap_err(),
            history::load_where(dir.path(), |_| false).unwrap_err(),
        ] {
            assert!(e.starts_with(&line) && e.contains(why), "{bad:?}: {e}");
        }
    }
    assert!(
        history::load_where(&dir.path().join("none"), |_| true)
            .unwrap()
            .is_empty()
    );
}

/// `history --check` from the two records `load_for_check` reads prints
/// what it prints from the whole history: the previous record must have
/// the latest's algorithm name and text, statistic, environment and data
/// scale, and only completed records count.
#[test]
fn check_from_two_records_equals_check_from_all() {
    let dir = Scratch::results("c2-hist-check");
    let v = |alg: &str, outcome: &str, run: &str, mean: f64| {
        let mut r = rec(alg, outcome, run);
        r["tasks"]["Q"]["metrics"]["time_ns"]["mean"] = json!(mean);
        r
    };
    let mut other_text = v("a.alg", "completed", "2", 2.0);
    other_text["alg_hash"] = json!("murmur3:other");
    let mut other_env = v("a.alg", "completed", "3", 3.0);
    other_env["env_key"] = json!({"cpu_model": "x"});
    let mut other_scale = v("a.alg", "completed", "4", 4.0);
    other_scale["properties"] = json!({"graph.scale": "full"});
    let mut other_stat = v("a.alg", "completed", "5", 5.0);
    other_stat["stat"] = json!(history::STAT_PROCESSES);
    let recs = [
        v("a.alg", "completed", "1", 1.0),
        other_text,
        other_env,
        other_scale,
        other_stat,
        v("a.alg", "failed", "6", 6.0),
        v("b.alg", "completed", "7", 7.0),
        v("a.alg", "completed", "8", 1.5),
        v("b.alg", "failed", "9", 9.0),
    ];
    for n in 0..=recs.len() {
        let _ = std::fs::remove_file(dir.path().join(history::FILE));
        history::append(dir.path(), &recs[..n]).unwrap();
        let all = history::load(dir.path()).unwrap();
        for alg in [None, Some("a.alg"), Some("b.alg"), Some("c.alg")] {
            let two = history::load_for_check(dir.path(), alg).unwrap();
            assert!(two.len() <= 2);
            assert_eq!(
                history::check(&two, alg),
                history::check(&all, alg),
                "{n} {alg:?}"
            );
        }
    }
    // With all nine: `a.alg`'s latest (8) against 1, the only record of the
    // same text, statistic, environment and scale.
    let two = history::load_for_check(dir.path(), Some("a.alg")).unwrap();
    assert_eq!(
        two.iter().map(|r| r.run_id.as_str()).collect::<Vec<_>>(),
        ["1", "8"]
    );
}
