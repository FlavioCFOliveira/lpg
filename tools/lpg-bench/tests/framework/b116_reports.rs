//! rmp #116: the six report tasks with Lucene's selection and aggregation
//! rules (`ReportTask.java` and the `Rep*Task.java` @ `3d903e3`), the
//! latency percentiles, and the results file round trip.

use lpg_bench::report::{self, Kind};
use lpg_bench::stats::{Outcome, TaskStats, Welford};
use serde_json::Value;

use crate::support::{self, Scratch};

/// Two rounds of `{ CountA } : 3` and `CountB`, inside `Rounds`, then
/// the six reports.
const ALG: &str = "print.props=false\nlog.step=0\nx=col:p:q\n\
{ \"Rounds\"\n  { CountA } : 3\n  CountB\n  NewRound\n} : 2\n\
RepAll\nRepSumByName\nRepSumByNameRound\nRepSelectByPref Count\nRepSumByPref CountA\nRepSumByPrefRound Count\n";

fn rows(r: &Value) -> Vec<(String, Value, u64, u64)> {
    r["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["name"].as_str().unwrap().to_owned(),
                row["round"].clone(),
                row["stats"]["runs"].as_u64().unwrap(),
                row["stats"]["records"].as_u64().unwrap(),
            )
        })
        .collect()
}

fn reports() -> (lpg_bench::Benchmark, Vec<Value>) {
    let (b, _, _) = support::run(ALG, 3);
    let r: Vec<Value> = b
        .run_data()
        .reports()
        .into_iter()
        .filter(|x| x["type"] == "report")
        .collect();
    let names: Vec<String> = r
        .iter()
        .map(|x| format!("{} {}", x["task"], x["prefix"]))
        .collect();
    assert_eq!(r.len(), 6, "{names:?}");
    (b, r)
}

fn r(round: Option<u64>) -> Value {
    round.map_or(Value::Null, Value::from)
}

#[test]
fn rep_all() {
    let (_, reps) = reports();
    let x = &reps[0];
    assert_eq!(x["task"], "RepAll");
    assert_eq!(
        (x["reported"].as_u64(), x["out_of"].as_u64()),
        (Some(11), Some(11))
    );
    let names: Vec<String> = rows(x).into_iter().map(|r| r.0).collect();
    assert_eq!(
        names,
        [
            "Rounds_2", "Seq_3", "CountA", "CountA", "CountA", "CountB", "Seq_3", "CountA",
            "CountA", "CountA", "CountB"
        ]
    );
}

#[test]
fn rep_sum_by_name() {
    let (b, reps) = reports();
    let x = &reps[1];
    assert_eq!(
        rows(x),
        vec![
            ("Rounds_2".into(), r(Some(0)), 1, 10),
            ("Seq_3".into(), r(None), 2, 6),
            ("CountA".into(), r(None), 6, 6),
            ("CountB".into(), r(None), 2, 4),
        ]
    );
    // Elapsed and the per-run Welford aggregate are the sums of the runs.
    let all = b.run_data().points().task_stats();
    let a: Vec<&TaskStats> = all.iter().filter(|s| s.name == "CountA").collect();
    let row = &x["rows"][2]["stats"];
    assert_eq!(
        row["elapsed_ns"].as_u64().unwrap(),
        a.iter().map(|s| s.elapsed_ns).sum::<u64>()
    );
    assert_eq!(row["elapsed_welford"]["n"], 6);
    let mean = a.iter().map(|s| s.elapsed_ns as f64).sum::<f64>() / 6.0;
    assert!((row["elapsed_welford"]["mean_ns"].as_f64().unwrap() - mean).abs() < 1e-6 * mean);
}

#[test]
fn rep_sum_by_name_round() {
    let (_, reps) = reports();
    assert_eq!(
        rows(&reps[2]),
        vec![
            ("Rounds_2".into(), r(Some(0)), 1, 10),
            ("Seq_3".into(), r(Some(0)), 1, 3),
            ("CountA".into(), r(Some(0)), 3, 3),
            ("CountB".into(), r(Some(0)), 1, 2),
            ("Seq_3".into(), r(Some(1)), 1, 3),
            ("CountA".into(), r(Some(1)), 3, 3),
            ("CountB".into(), r(Some(1)), 1, 2),
        ]
    );
}

#[test]
fn rep_select_by_pref() {
    let (_, reps) = reports();
    let x = &reps[3];
    assert_eq!(
        (x["reported"].as_u64(), x["out_of"].as_u64()),
        (Some(8), Some(11))
    );
    assert_eq!(x["prefix"], "Count");
    assert_eq!(rows(x).len(), 8);
}

#[test]
fn rep_sum_by_pref() {
    let (_, reps) = reports();
    assert_eq!(rows(&reps[4]), vec![("CountA".into(), r(None), 6, 6)]);
    assert_eq!(reps[4]["reported"], 6);
}

#[test]
fn rep_sum_by_pref_round() {
    let (b, reps) = reports();
    assert_eq!(
        rows(&reps[5]),
        vec![
            ("CountA".into(), r(Some(0)), 3, 3),
            ("CountB".into(), r(Some(0)), 1, 2),
            ("CountA".into(), r(Some(1)), 3, 3),
            ("CountB".into(), r(Some(1)), 1, 2),
        ]
    );
    // The text form: title with Lucene's counts, the by-round column, units.
    let stats = b.run_data().points().task_stats();
    let rep = report::compute(Kind::SumByPrefRound, Some("Count"), &stats);
    let text = report::render(&rep, b.run_data());
    assert!(
        text.contains("Report sum by Prefix (Count) and Round (4 about 8 out of 12)"),
        "{text}"
    );
    // (12: the root sequence ended after the reports ran.)
    let header = text.lines().find(|l| l.starts_with("Operation")).unwrap();
    for h in [
        "round",
        "col",
        "runCnt",
        "recsPerRun",
        "rec/s",
        "elapsedSec[s]",
        "alloc[B]",
        "read_bytes[B]",
        "notes",
    ] {
        assert!(header.contains(h), "{h} not in {header}");
    }
    // `frees[#]` is unavailable with its reason under the table.
    assert!(
        text.contains("n/a in frees[#]: mod-alloc 1.1.0 counts no deallocation"),
        "{text}"
    );
}

fn stat(
    name: &str,
    run: u64,
    round: usize,
    elapsed: u64,
    records: u64,
    outcome: Outcome,
) -> TaskStats {
    let ok = outcome == Outcome::Ok;
    TaskStats {
        name: name.into(),
        depth: 0,
        line: 1,
        thread: "0".into(),
        tid: 1,
        run_num: run,
        round: Some(round),
        start_ns: run,
        mono_start_ns: run,
        mono_end_ns: run + elapsed,
        elapsed_ns: elapsed,
        parallel_tasks: 0,
        records,
        num_runs: u64::from(ok),
        elapsed: if ok {
            Welford::of(elapsed as f64)
        } else {
            Welford::default()
        },
        counts_by_time: None,
        resources: Default::default(),
        shared: false,
        needs_batching: false,
        outcome,
        failed: u64::from(!ok),
        label: None,
    }
}

/// Failed runs are excluded from the aggregates and listed; a row whose
/// runs all failed has no figures.
#[test]
fn failures_are_listed_not_aggregated() {
    let s = vec![
        stat("A", 0, 0, 10, 1, Outcome::Ok),
        stat("A", 1, 0, 1000, 0, Outcome::Failed("boom".into())),
        stat("A", 2, 1, 30, 1, Outcome::Ok),
        stat("B", 3, 1, 5, 0, Outcome::TimedOut("late".into())),
    ];
    let r = report::compute(Kind::SumByName, None, &s);
    assert_eq!(r.rows.len(), 2);
    let a = r.rows[0].stats.as_ref().unwrap();
    assert_eq!(
        (a.num_runs, a.elapsed_ns, a.records, a.round),
        (2, 40, 2, None)
    );
    assert_eq!(a.elapsed.n, 2);
    assert_eq!(a.elapsed.sd(), Some((200.0f64).sqrt()));
    assert_eq!(r.rows[0].failures.len(), 1);
    assert!(r.rows[1].stats.is_none());
    assert_eq!(r.rows[1].failures[0].2.kind(), "timed out");
}

/// Percentiles of a known distribution equal HdrHistogram's at 3
/// significant digits (values below 2048 are exact at 3 digits).
#[test]
fn latency_percentiles_equal_hdrhistogram() {
    let mut points = lpg_bench::stats::Points::default();
    let mut reference = hdrhistogram::Histogram::<u64>::new(3).unwrap();
    for v in 1..=1000u64 {
        let p = points.mark_start();
        points.mark_end(p, stat("L", 0, 0, v, 1, Outcome::Ok), None);
        reference.record(v).unwrap();
    }
    let l = points.latency("L").unwrap();
    for (q, want) in [
        (0.5, 500),
        (0.9, 900),
        (0.99, 990),
        (0.999, 999),
        (1.0, 1000),
    ] {
        assert_eq!(l.service.value_at_quantile(q), want, "q {q}");
        assert_eq!(reference.value_at_quantile(q), want, "q {q}");
    }
    assert_eq!(l.service.max(), 1000);
    assert!(l.response.is_empty(), "unpaced: no response time");
    // Large values: the framework's histogram equals HdrHistogram's.
    let mut points = lpg_bench::stats::Points::default();
    let mut reference = hdrhistogram::Histogram::<u64>::new(3).unwrap();
    for i in 1..=5000u64 {
        let v = i * i * 37 + 12_345;
        let p = points.mark_start();
        points.mark_end(
            p,
            stat("M", 0, 0, v, 1, Outcome::Ok),
            Some(v.saturating_sub(7)),
        );
        reference.record(v).unwrap();
    }
    let l = points.latency("M").unwrap();
    for q in [0.5, 0.9, 0.99, 0.999] {
        assert_eq!(
            l.service.value_at_quantile(q),
            reference.value_at_quantile(q)
        );
    }
    // JSON round trip keeps every percentile.
    let j = lpg_bench::results::histogram_json("M", "service", &l.service);
    let back = lpg_bench::results::histogram_from_json(&j).unwrap();
    for q in [0.5, 0.9, 0.99, 0.999, 1.0] {
        assert_eq!(back.value_at_quantile(q), l.service.value_at_quantile(q));
    }
    assert_eq!(back.len(), 5000);
}

/// The results file parses back into the same aggregates as the text
/// report.
#[test]
fn results_file_round_trip() {
    let (b, reps) = reports();
    let dir = Scratch::results("results-roundtrip");
    let header = serde_json::json!({"type": "run", "alg_text": ALG});
    let end = serde_json::json!({"type": "end", "outcome": "completed"});
    let path = lpg_bench::results::write(dir.path(), b.run_data(), &header, &end).unwrap();
    let lines = lpg_bench::results::read_expanded(&path).unwrap();
    assert_eq!(lines.first().unwrap()["type"], "run");
    assert_eq!(lines.last().unwrap()["type"], "end");
    let stats: Vec<&Value> = lines.iter().filter(|l| l["type"] == "task_stat").collect();
    assert_eq!(stats.len(), 12, "11 runs and the root sequence");
    // Re-aggregate by name from the task_stat lines.
    let mut by: Vec<(String, u64, u64, u64)> = Vec::new();
    // The root sequence ("Seq") ended after RepSumByName ran.
    for s in stats.iter().filter(|s| s["name"] != "Seq") {
        let n = s["name"].as_str().unwrap().to_owned();
        let (runs, rec, el) = (
            s["runs"].as_u64().unwrap(),
            s["records"].as_u64().unwrap(),
            s["elapsed_ns"].as_u64().unwrap(),
        );
        match by.iter_mut().find(|x| x.0 == n) {
            Some(x) => {
                x.1 += runs;
                x.2 += rec;
                x.3 += el;
            }
            None => by.push((n, runs, rec, el)),
        }
    }
    let rep = lines
        .iter()
        .find(|l| l["type"] == "report" && l["task"] == "RepSumByName")
        .unwrap();
    assert_eq!(rep, &reps[1]);
    let from_report: Vec<(String, u64, u64, u64)> = rep["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["name"].as_str().unwrap().to_owned(),
                r["stats"]["runs"].as_u64().unwrap(),
                r["stats"]["records"].as_u64().unwrap(),
                r["stats"]["elapsed_ns"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(by, from_report);
    // The text report shows the same runCnt and recsPerRun.
    let pts: Vec<TaskStats> = b
        .run_data()
        .points()
        .task_stats()
        .into_iter()
        .filter(|s| s.name != "Seq")
        .collect();
    let text = report::render(&report::compute(Kind::SumByName, None, &pts), b.run_data());
    let mut checked = 0;
    for (i, (name, runs, rec, _)) in by.iter().enumerate() {
        let line = text.lines().find(|l| l.starts_with(name.as_str())).unwrap();
        if i % 2 == 1 {
            // Lucene's alternate-line marking; checked through the JSON.
            continue;
        }
        let cells: Vec<&str> = line.split_whitespace().collect();
        assert_eq!(cells[3], runs.to_string(), "{line}");
        assert_eq!(cells[4], (rec / runs).to_string(), "{line}");
        checked += 1;
    }
    assert_eq!(checked, 2);
    // Histograms parse back with their percentiles (at most the exact
    // maximum, rmp #292).
    for h in lines.iter().filter(|l| l["type"] == "histogram") {
        let back = lpg_bench::results::histogram_from_json(h).unwrap();
        assert_eq!(
            back.value_at_quantile(0.99).min(h["max"].as_u64().unwrap()),
            h["p99"].as_u64().unwrap()
        );
        assert_eq!(back.len(), h["count"].as_u64().unwrap());
    }
}

/// rmp #129, probe overhead: a row whose counting-allocator overhead (its
/// allocations times the calibrated cost of one, the `allocProbe` column)
/// exceeds 1 % of its elapsed time carries the note `allocProbe>1%`; a row
/// that does not allocate does not. `Allocs` makes 200 000 small
/// allocations back to back (each costs a few ns more when counted, a
/// share far above 1 % of an allocation's own time); `Busy` spins 50 ms
/// without allocating.
#[test]
fn allocation_heavy_rows_are_flagged_above_one_percent_probe_overhead() {
    use std::sync::Arc;
    let log = Arc::new(support::Log::default());
    let mut reg = support::registry(&log);
    support::add(&mut reg, &log, "Allocs", |_, _| {
        let mut keep = 0usize;
        for i in 0..200_000usize {
            let b = std::hint::black_box(Box::new(i));
            keep = keep.wrapping_add(*b);
        }
        Ok(u64::from(std::hint::black_box(keep) > 0))
    });
    let text = "print.props=false\nlog.step=0\n{ \"A\" Allocs } : 3\n{ \"B\" Busy } : 2\n";
    let mut b = lpg_bench::Benchmark::from_text(text, &[], &reg, support::opts(5)).expect("build");
    b.execute().expect("run");
    let stats = b.run_data().points().task_stats();
    let rep = report::compute(Kind::SumByName, None, &stats);
    let out = report::render(&rep, b.run_data());
    let line = |name: &str| {
        out.lines()
            .find(|l| l.starts_with(&format!("{name} ")))
            .unwrap_or_else(|| panic!("no row {name} in\n{out}"))
            .to_owned()
    };
    let row = |name: &str| {
        rep.rows
            .iter()
            .find(|r| r.name == name)
            .and_then(|r| r.stats.clone())
            .unwrap_or_else(|| panic!("no row {name}"))
    };
    // rmp #305: the rule on fixed calibrations, so that no figure that
    // depends on the load decides the outcome. The counts are exact: 600 000
    // counted allocations in `Allocs`, a handful in `Busy`. At 1 µs of
    // calibrated overhead per allocation, `Allocs` is flagged unless its
    // three runs took 60 s; `Busy` (2 × 50 ms of spinning, at least 100 ms
    // whatever the load) is not unless it allocated 1 000 times. At 0 ns
    // nothing is.
    let a = row("Allocs");
    let busy = row("Busy");
    assert!(
        a.resources.alloc.as_ref().unwrap().count >= 600_000,
        "{a:?}"
    );
    let fixed = |pair_ns: f64| {
        Ok(lpg_bench::probes::calibrate::AllocOverhead {
            counted_ns: pair_ns + 10.0,
            uncounted_ns: 10.0,
            threads: 1,
            counted_mt_ns: pair_ns + 10.0,
            uncounted_mt_ns: 10.0,
        })
    };
    assert!(report::alloc_probe_above_1pct(&a, &fixed(1_000.0)));
    assert!(!report::alloc_probe_above_1pct(&busy, &fixed(1_000.0)));
    assert!(!report::alloc_probe_above_1pct(&a, &fixed(0.0)));
    assert!(!report::alloc_probe_above_1pct(
        &a,
        &Err("counting off".to_owned())
    ));
    // The rendered rows apply the rule to the run's own calibration.
    let ovh = &b.run_data().calibration().alloc_overhead;
    for (name, s) in [("Allocs", &a), ("Busy", &busy)] {
        assert_eq!(
            line(name).contains("allocProbe>1%"),
            report::alloc_probe_above_1pct(s, ovh),
            "{name}: {ovh:?}\n{out}"
        );
    }
    assert!(
        out.contains("allocProbe>1% = the counting allocator"),
        "{out}"
    );
}
