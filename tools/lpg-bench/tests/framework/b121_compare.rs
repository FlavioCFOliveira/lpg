//! rmp #121: the competition statistics on fixed inputs (hand-computed,
//! luceneutil's constants), the result verification, and three
//! comparisons through `lpg-bench compare` (A/A over 10 iterations, a
//! planted extra cost, a planted wrong result). The comparisons build
//! lpg-bench and lpg in the `lab` profile (minutes each), so they are
//! ignored by default: run them with
//! `cargo nextest run --run-ignored only -E 'test(/b121/)'` inside the
//! cargo lock (they start `cargo build`).

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use lpg_bench::competition::{
    CheckSet, InProcess, Metric, Moments, ProcessResults, Sample, median, significance, summarize,
    verify,
};
use serde_json::{Value, json};

use crate::support::{Scratch, bin, results_base, synthetic};

fn sample(name: &str, run: u64, start_ns: u64, elapsed_ns: u64) -> Sample {
    Sample::from_json(&json!({
        "name": name, "thread": "0", "run": run, "start_ns": start_ns,
        "elapsed_ns": elapsed_ns, "outcome": "ok", "resources": {},
    }))
    .unwrap()
}

#[test]
fn luceneutil_constants() {
    let d = InProcess::DEFAULT;
    assert_eq!(
        (d.warmup_ns, d.warm_skip, d.slow_skip_pct),
        (5_000_000_000, 3, 10.0)
    );
    let cfg = lpg_bench::config::Config::from_properties([]).unwrap();
    assert_eq!(InProcess::from_config(&cfg).unwrap(), d);
    assert_eq!(lpg_bench::competition::ALPHA, 0.05);
    assert_eq!(median(&mut [3.0, 1.0, 2.0]), Some(2.0));
    assert_eq!(median(&mut [4.0, 1.0, 3.0, 2.0]), Some(2.5));
    assert_eq!(median(&mut []), None);
    assert_eq!(lpg_bench::compare::rotation(0, 2), vec![0, 1]);
    assert_eq!(lpg_bench::compare::rotation(1, 2), vec![1, 0]);
    assert_ne!(
        lpg_bench::compare::iteration_seed(7, 1),
        lpg_bench::compare::iteration_seed(7, 2)
    );
}

/// luceneutil `agg`: runs ending within `warmup.sec` dropped, then the
/// first `warm.skip` runs by order, then the slowest `int(n · 10 %)`,
/// then the median.
#[test]
fn in_process_selection() {
    let p = InProcess {
        warmup_ns: 1_000,
        warm_skip: 3,
        slow_skip_pct: 10.0,
    };
    // Run 0 ends at 500 < 1000: warmup. Runs 1-3: warm skip. Then 20 runs
    // with elapsed 100..=119 plus one outlier 10 000: 21 kept → int(2.1)
    // = 2 slowest dropped (10 000 and 119).
    let mut v = vec![sample("T", 0, 0, 500)];
    let mut t = 2_000;
    for i in 1..=3u64 {
        v.push(sample("T", i, t, 1));
        t += 10;
    }
    for (k, e) in (100..=119u64).chain([10_000]).enumerate() {
        v.push(sample("T", 4 + k as u64, t, e));
        t += 20_000;
    }
    let s = summarize(&v, &p);
    let tv = &s.tasks["T"];
    assert_eq!((tv.runs, tv.kept), (25, 19));
    assert_eq!(
        (
            tv.dropped.warmup,
            tv.dropped.warm_skip,
            tv.dropped.slow_skip
        ),
        (1, 3, 2)
    );
    // Kept: 100..=118 → median 109.
    assert_eq!(tv.values[&Metric::Time], Ok(109.0));
}

/// The significance test on fixed inputs, by hand: b = 10, 12, 14 and
/// c = 13, 15, 17 (means 12 and 15, sd 2 and 2); pooled sd = 2;
/// t = 3 / (2 · √(2/3)) = 1.8371173…; df = 2 · 3 − 2 = 4; p = the
/// two-sided Student t tail = 0.1400660 (rmp #273; the normal tail of
/// luceneutil gave 0.0661926); pct = +25 %; range (13 − 14)/14 =
/// −7.142857 % to (17 − 10)/10 = +70 %.
#[test]
fn significance_by_hand() {
    let b = Moments::of(&[10.0, 12.0, 14.0]).unwrap();
    let c = Moments::of(&[13.0, 15.0, 17.0]).unwrap();
    assert_eq!((b.mean, b.sd, b.n), (12.0, Some(2.0), 3));
    let r = significance(&b, &c);
    assert_eq!(r.pooled_sd, Some(2.0));
    assert!(
        (r.t.unwrap() - 1.837_117_307_087_383_6).abs() < 1e-12,
        "{:?}",
        r.t
    );
    assert_eq!(r.df, Some(4));
    assert!((r.p - 0.140_065_98).abs() < 1e-7, "{}", r.p);
    assert!(!r.significant, "p > 0.05");
    assert!((r.pct.unwrap() - 25.0).abs() < 1e-12);
    assert!((r.range_low.unwrap() + 100.0 / 14.0).abs() < 1e-12);
    assert!((r.range_high.unwrap() - 70.0).abs() < 1e-12);
    assert_eq!(r.verdict(Metric::Time), "no significant difference");
    // 10 samples a side, 3 sd apart: significant, a regression.
    let b = Moments::of(&[
        100.0, 101.0, 99.0, 100.0, 102.0, 98.0, 100.0, 101.0, 99.0, 100.0,
    ])
    .unwrap();
    let c = Moments::of(&[
        110.0, 111.0, 109.0, 110.0, 112.0, 108.0, 110.0, 111.0, 109.0, 110.0,
    ])
    .unwrap();
    let r = significance(&b, &c);
    assert!(r.significant && r.p <= 0.05, "{r:?}");
    assert_eq!(r.verdict(Metric::Time), "REGRESSION (higher cost)");
    // luceneutil: p = 1, not tested, when both sd are 0 or counts differ.
    let z = Moments::of(&[5.0, 5.0]).unwrap();
    let r = significance(&z, &z);
    assert_eq!((r.p, r.significant), (1.0, false));
    assert!(
        r.verdict(Metric::Time)
            .starts_with("not tested: both standard deviations are 0")
    );
    let r = significance(
        &Moments::of(&[1.0, 2.0]).unwrap(),
        &Moments::of(&[1.0, 2.0, 3.0]).unwrap(),
    );
    assert!(
        r.verdict(Metric::Time)
            .contains("sample counts differ (2 vs 3)")
    );
}

/// rmp #273: the two-sided Student t tail against reference values,
/// computed independently by numerical integration of the t density
/// (midpoint rule, 2·10^5 steps, `lgamma`), at even and odd df, to 4
/// significant digits and better; and the n = 3 case of rmp #259 FINDING
/// FD3 (t = 2.000: luceneutil's normal tail printed 0.0455, Student
/// gives 0.1161, not significant).
#[test]
fn student_t_tail_matches_reference_values() {
    use lpg_bench::competition::student_t_two_sided;
    for (t, df, want) in [
        (2.0, 4, 0.116_116_52),
        (2.776_445, 4, 0.050_000_01),
        (4.302_653, 2, 0.049_999_99),
        (12.7062, 1, 0.050_000_02),
        (3.182_446, 3, 0.050_000_01),
        (2.228_139, 10, 0.049_999_99),
        (1.0, 10, 0.340_893_13),
        (3.0, 20, 0.007_075_90),
        (2.024_394, 38, 0.050_000_02),
        (2.0, 38, 0.052_685_07),
        (2.5, 7, 0.040_992_22),
    ] {
        let p = student_t_two_sided(t, df);
        assert!((p - want).abs() < 1e-7, "t {t} df {df}: {p} vs {want}");
        assert!(
            (p - want).abs() / want < 1e-4,
            "t {t} df {df}: {p} vs {want}"
        );
        assert_eq!(student_t_two_sided(-t, df), p, "symmetric");
    }
    assert_eq!(student_t_two_sided(0.0, 4), 1.0);
    assert_eq!(student_t_two_sided(f64::INFINITY, 4), 0.0);
    assert_eq!(student_t_two_sided(1.0, 0), 1.0);
    // FD3: n = 3 per side, t = 2.000.
    let b = Moments {
        n: 3,
        mean: 10.0,
        sd: Some(1.0),
    };
    let c = Moments {
        n: 3,
        mean: 10.0 + 2.0 * (2.0f64 / 3.0).sqrt(),
        sd: Some(1.0),
    };
    let r = significance(&b, &c);
    assert!((r.t.unwrap() - 2.0).abs() < 1e-12);
    assert!((r.p - 0.116_116_52).abs() < 1e-7, "{}", r.p);
    assert!(!r.significant);
    assert_eq!(r.verdict(Metric::Time), "no significant difference");
    assert_eq!(r.json(Metric::Time)["df"], 4);
}

#[test]
fn verification_names_the_key_and_both_values() {
    let set = |side: &str, i: usize, v: &str| CheckSet {
        side: side.into(),
        iteration: i,
        unordered: 0,
        checks: BTreeMap::from([("QueryAll | A | q | data v1".to_owned(), v.to_owned())]),
    };
    let ok = verify(&[set("baseline", 1, "x"), set("candidate", 1, "x")]).unwrap();
    assert_eq!((ok.processes, ok.verified), (2, 1));
    let e = verify(&[set("baseline", 1, "x"), set("candidate", 1, "y")]).unwrap_err();
    assert!(
        e.contains("QueryAll | A | q | data v1")
            && e.contains("baseline iteration 1: x")
            && e.contains("candidate iteration 1: y"),
        "{e}"
    );
}

/// A run of `body` on a small graph, as `compare` reads its process's
/// results file.
fn process(name: &str, side: &str, body: &str, sets: &[&str]) -> (CheckSet, Vec<Value>) {
    let work = Scratch::ram(&format!("b121-{name}"));
    let input = Scratch::results(&format!("b121-{name}-tasks"));
    let tasks = input.path().join("q.tasks");
    std::fs::write(&tasks, "C: MATCH (n:N) RETURN count(n) AS c\n").unwrap();
    let text = synthetic(500, 500).replace("batch.size=5000", "batch.size=10")
        + &format!(
            "tx.size=10\nsource.forever=true\ntasks.file={}\n\
             CreateDatabase\nBulkImport\nOpenSession\n{body}CloseSession\n",
            tasks.display()
        );
    let args: Vec<&str> = sets.iter().flat_map(|s| ["--set", s]).collect();
    let r = bin(&format!("b121-{name}"), &text, work.path(), &args, &[]);
    assert!(r.ok, "{}", r.all());
    let p = ProcessResults::from_lines(&r.lines).unwrap();
    let set = CheckSet {
        side: side.to_owned(),
        iteration: 1,
        unordered: p.unordered,
        checks: p.checks,
    };
    (set, r.lines)
}

/// rmp #601: when several threads write at once, two processes can hold
/// different data at the same data version, so the reads of that data are
/// counted and not compared across processes. Every other read is: a wrong
/// result planted in one, in the same algorithm, still fails the comparison.
#[test]
fn reads_beside_several_writers_are_not_compared_and_the_others_are() {
    let mixed = "{ \"Quiet\" TxRead(snapshot) } : 3\n\
                 { \"Mixed\"\n  { \"W\" AddNodes } : * : 20/sec &\n\
                 { \"L\" SetLabel(label=Hot) } : * : 20/sec &\n  [ \"R\" { QueryAll } : 1s ] : 2\n}\n\
                 { \"After\" QueryAll } : 3\n";
    let (base, _) = process("mixed-a", "baseline", mixed, &[]);
    let (same, lines) = process("mixed-b", "candidate", mixed, &[]);
    // The reads after the writers stopped read data they wrote.
    assert!(base.unordered >= 1 && same.unordered >= 1, "{base:?}");
    let v = verify(&[base.clone(), same.clone()]).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(v.unordered, base.unordered + same.unordered);
    let quiet = |s: &CheckSet| s.checks.keys().filter(|k| k.starts_with("TxRead")).count();
    assert_eq!((quiet(&base), quiet(&same)), (1, 1), "{base:?}");
    // The results file keeps the checks that are not compared.
    let marked = lines
        .iter()
        .filter(|l| l["type"] == "check" && l["unordered_writes"] == true)
        .count();
    assert_eq!(marked, same.unordered);

    let (wrong, _) = process(
        "mixed-c",
        "candidate",
        mixed,
        &["planted.task=TxRead(snapshot)", "planted.wrong=true"],
    );
    let e = verify(&[base, wrong]).expect_err("the planted wrong result must fail");
    assert!(
        e.contains("result mismatch on TxRead") && e.contains("(planted wrong result)"),
        "{e}"
    );
}

/// rmp #601: the writes of one thread have one order, in the background
/// or not, so every check stays in the comparison, and a wrong result
/// planted in a read of written data fails it.
///
/// The end of a sequence stops its background tasks, so the foreground waits
/// far longer than the three small writes take: every process then makes all
/// three.
#[test]
fn reads_after_one_writer_are_compared() {
    for (name, write) in [
        ("serial", "{ \"W\" AddNodes } : 3\n"),
        (
            "background",
            "{ \"M\"\n  { \"W\" AddNodes } : 3 &\n  Wait(2)\n}\n",
        ),
    ] {
        let body = format!("{write}{{ \"After\" QueryAll }} : 3\n");
        let run =
            |side: &str, sets: &[&str]| process(&format!("one-{name}-{side}"), side, &body, sets).0;
        let base = run("baseline", &[]);
        assert_eq!(base.unordered, 0, "{name}: {base:?}");
        assert!(
            base.checks.keys().any(|k| k.starts_with("QueryAll")),
            "{name}: {base:?}"
        );
        let same = run("candidate", &[]);
        assert!(verify(&[base.clone(), same]).is_ok(), "{name}");
        let wrong = run(
            "candidate",
            &["planted.task=QueryAll", "planted.wrong=true"],
        );
        let e = verify(&[base, wrong]).expect_err(name);
        assert!(e.contains("result mismatch on QueryAll"), "{name}: {e}");
    }
}

// ------------------------------------------------------------ comparisons

const ALG: &str = "graph.source=synthetic\nsynthetic.nodes=2000\nsynthetic.edges=4000\nsynthetic.types=2\n\
synthetic.skew=1.0\nbatch.size=5000\nmemory.cap=64M\nlog.step=0\nwarmup.sec=0\ntask.repeat.count=20\n\
print.props=false\n\
ResetSystemErase\nCreateDatabase\nBulkImport\nGraphDigest\n{ \"Waits\" Wait(0.002) } : 20\n{ \"Counts\" Warm } : 5\nCloseDatabase\n";

struct Compared {
    ok: bool,
    out: String,
    report: Option<Value>,
    /// `compare.txt` and `compare.md` of the comparison.
    txt: Option<String>,
    md: Option<String>,
    /// The records of `history.jsonl`.
    history: Vec<Value>,
    /// The comparison directory's entries.
    entries: Vec<String>,
}

fn compare(name: &str, iterations: usize, sets: &[&str]) -> Compared {
    compare_with(name, iterations, sets, &[])
}

fn compare_with(name: &str, iterations: usize, sets: &[&str], extra: &[&str]) -> Compared {
    let work = Scratch::ram(&format!("b121-{name}"));
    let results = Scratch::results(&format!("b121-{name}"));
    let scratch = Scratch::results(&format!("b121-{name}-scratch"));
    let alg = results.path().join("cmp.alg");
    std::fs::write(&alg, ALG).unwrap();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_lpg-bench"));
    cmd.arg("compare").arg("--baseline").arg(&repo).arg(&alg);
    cmd.args(["--iterations", &iterations.to_string()]);
    for s in sets {
        cmd.args(["--candidate-set", s]);
    }
    cmd.args(extra);
    let out = cmd
        .env("LPG_BENCH_WORK_DIR", work.path())
        .env("LPG_BENCH_RESULTS_DIR", results.path())
        .env("LPG_BENCH_SCRATCH_DIR", scratch.path())
        .env("LPG_BENCH_SEED", "5")
        .output()
        .unwrap();
    let mut text = format!(
        "{}\n--- stderr ---\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // A failed build: its log, before the results directory is deleted.
    if let Some(log) = text
        .lines()
        .find_map(|l| l.split("; see ").nth(1))
        .map(|p| p.trim().to_owned())
        && let Ok(l) = std::fs::read_to_string(&log)
    {
        let tail: Vec<&str> = l.lines().rev().take(40).collect();
        text.push_str(&format!(
            "\n--- build log tail ---\n{}",
            tail.into_iter().rev().collect::<Vec<_>>().join("\n")
        ));
    }
    let cdir = text
        .lines()
        .find_map(|l| l.strip_prefix("report: "))
        .and_then(|p| Path::new(p.trim()).parent().map(Path::to_path_buf));
    let read = |f: &str| {
        cdir.as_ref()
            .and_then(|d| std::fs::read_to_string(d.join(f)).ok())
    };
    let report = read("compare.json").map(|t| serde_json::from_str(&t).unwrap());
    let (txt, md) = (read("compare.txt"), read("compare.md"));
    let entries = cdir
        .as_ref()
        .and_then(|d| std::fs::read_dir(d).ok())
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    let history = std::fs::read_to_string(results.path().join("history.jsonl"))
        .map(|t| {
            t.lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        })
        .unwrap_or_default();
    // Every build directory of the comparison is gone.
    let root = lpg_bench::compare::target_root(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
    let left: Vec<_> = std::fs::read_dir(&root)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("compare-") && n.contains("-compare-cmp-"))
        .collect();
    assert!(left.is_empty(), "target directories left: {left:?}\n{text}");
    assert!(
        std::fs::read_dir(scratch.path()).unwrap().next().is_none(),
        "scratch left\n{text}"
    );
    let _ = results_base();
    Compared {
        ok: out.status.success(),
        out: text,
        report,
        txt,
        md,
        history,
        entries,
    }
}

/// rmp #317: `compare --profile cpu|heap` on an A/A comparison of a small
/// real lpg database: the figures are those of the measured processes
/// only (every row's n is the iteration count; `compare.txt` is the last
/// iteration's report, printed before profiling, followed by the profile
/// section; `compare.json` differs only by its `profile` member); one
/// profiled process per competitor, out of the history; a profile section
/// per named task with both competitors and the inline-frame note.
fn compare_profiled(profiler: &str) {
    let c = compare_with(&format!("prof{profiler}"), 2, &[], &["--profile", profiler]);
    assert!(c.ok, "{}", c.out);
    let r = c.report.unwrap();
    // The figures: 2 measured processes per competitor, none profiled.
    for key in ["CreateDatabase", "BulkImport", "Wait(0.002)"] {
        let x = row(&r, key, "time_ns");
        assert_eq!(x["baseline"]["n"], 2, "{key}: {x}");
        assert_eq!(x["candidate"]["n"], 2, "{key}: {x}");
    }
    assert_eq!(r["verification"]["processes"], 4, "{}", r["verification"]);
    let txt = c.txt.unwrap();
    let (figures, section) = txt
        .split_once("\n------------> Profiles per competitor")
        .unwrap_or_else(|| panic!("{txt}"));
    // The report printed after the last measured iteration, unchanged.
    assert!(c.out.contains(figures.trim_end()), "{}", c.out);
    let md = c.md.unwrap();
    assert!(md.contains("## Profiles per competitor"), "{md}");
    let p = &r["profile"];
    assert_eq!(p["profiler"], profiler);
    for (i, side) in ["baseline", "candidate"].iter().enumerate() {
        assert_eq!(p["competitors"][i]["name"], *side, "{p}");
        assert!(p["competitors"][i]["unavailable"].is_null(), "{p}");
        assert!(
            c.entries.contains(&format!("{side}-profile")),
            "{:?}",
            c.entries
        );
    }
    let tasks = p["tasks"].as_array().unwrap();
    assert!(!tasks.is_empty(), "{p}");
    let note = p["inline_frames"].as_str().unwrap();
    for t in tasks {
        for side in ["baseline", "candidate"] {
            assert_eq!(t[side]["inline_frames"], note, "{t}");
        }
        assert!(
            section.contains(&format!("Task {}:", t["task"].as_str().unwrap())),
            "{section}"
        );
    }
    let measured = if profiler == "cpu" {
        "samples"
    } else {
        "allocations"
    };
    let profiled_both = tasks.iter().any(|t| {
        ["baseline", "candidate"]
            .iter()
            .all(|s| t[s][measured].as_u64().is_some_and(|n| n > 0))
    });
    assert!(profiled_both, "no task profiled on both sides: {p}");
    // Out of the history: the comparison's two records only.
    assert_eq!(c.history.len(), 2, "{:?}", c.history);
    assert!(
        c.history.iter().all(|h| h["profiled"].is_null()),
        "{:?}",
        c.history
    );
}

#[test]
#[ignore = "builds lpg in the lab profile (minutes); run with --run-ignored inside the cargo lock"]
fn compare_profile_cpu_per_competitor() {
    compare_profiled("cpu");
}

#[test]
#[ignore = "builds lpg in the lab profile (minutes); run with --run-ignored inside the cargo lock"]
fn compare_profile_heap_per_competitor() {
    compare_profiled("heap");
}

fn row<'a>(r: &'a Value, key: &str, metric: &str) -> &'a Value {
    r["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["key"] == key && x["metric"] == metric)
        .unwrap_or_else(|| panic!("{key} {metric} not in {r}"))
}

/// A/A over 10 iterations: runs, rotates the order, reports every task,
/// passes the load-digest check (rmp #207), prints space before and after
/// and deletes its target directories.
#[test]
#[ignore = "builds lpg in the lab profile (minutes); run with --run-ignored inside the cargo lock"]
fn a_a_over_10_iterations() {
    let c = compare("aa", 10, &[]);
    assert!(c.ok, "{}", c.out);
    let r = c.report.unwrap();
    assert_eq!(r["iterations_done"], 10);
    let orders: Vec<String> = r["seeds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["order"].to_string())
        .collect();
    assert_eq!(orders[0], "[\"baseline\",\"candidate\"]");
    assert_eq!(orders[1], "[\"candidate\",\"baseline\"]");
    let seeds: std::collections::BTreeSet<String> = r["seeds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["seed"].to_string())
        .collect();
    assert_eq!(seeds.len(), 10, "a new seed per iteration");
    for key in [
        "ResetSystemErase",
        "CreateDatabase",
        "BulkImport",
        "GraphDigest",
        "Waits_20",
        "Wait(0.002)",
        "Warm",
        "CloseDatabase",
    ] {
        let x = row(&r, key, "time_ns");
        assert_eq!(x["baseline"]["n"], 10, "{key}: {x}");
        assert_eq!(x["candidate"]["n"], 10, "{key}: {x}");
    }
    assert!(
        r["verification"]["verified"].as_u64().unwrap() >= 2,
        "{}",
        r["verification"]
    );
    assert!(
        c.out.contains("graph digest after loading")
            || r["verification"]["verified"].as_u64().unwrap() > 0
    );
    assert!(
        c.out.contains("before (build)") && c.out.contains("after"),
        "{}",
        c.out
    );
}

/// A candidate with a planted extra cost of 5 ms CPU on `Wait(0.002)` is
/// reported significant (p ≤ 0.05) on that task.
#[test]
#[ignore = "builds lpg in the lab profile (minutes); run with --run-ignored inside the cargo lock"]
fn planted_extra_cost_is_significant() {
    let c = compare("cost", 5, &["planted.task=Wait(0.002)", "planted.cost=5ms"]);
    assert!(c.ok, "{}", c.out);
    let r = c.report.unwrap();
    let x = row(&r, "Wait(0.002)", "time_ns");
    let cmp = &x["comparison"];
    println!("{x:#}");
    assert!(cmp["p"].as_f64().unwrap() <= 0.05, "{x}");
    assert_eq!(cmp["significant"], true, "{x}");
    assert!(
        cmp["pct"].as_f64().unwrap() > 100.0,
        "2 ms + 5 ms against 2 ms: {x}"
    );
    let cpu = row(&r, "Wait(0.002)", "cpu_us");
    assert!(cpu["candidate"]["mean"].as_f64().unwrap() > cpu["baseline"]["mean"].as_f64().unwrap());
}

/// A candidate with a planted wrong result fails, naming the task and both
/// checksums; no figure is kept.
#[test]
#[ignore = "builds lpg in the lab profile (minutes); run with --run-ignored inside the cargo lock"]
fn planted_wrong_result_fails_naming_both_checksums() {
    let c = compare(
        "wrong",
        2,
        &["planted.task=GraphDigest", "planted.wrong=true"],
    );
    assert!(!c.ok, "{}", c.out);
    assert!(
        c.out.contains("result mismatch on graph digest at line"),
        "{}",
        c.out
    );
    assert!(c.out.contains("(planted wrong result)"), "{}", c.out);
    let mismatch = c
        .out
        .lines()
        .find(|l| l.contains("result mismatch"))
        .unwrap();
    assert!(
        mismatch.contains("baseline iteration 1:") && mismatch.contains("candidate iteration 1:"),
        "{mismatch}"
    );
    assert!(c.report.is_none(), "a failed comparison keeps no report");
}

/// rmp #129: `planted.cost` takes a duration or a percentage of the run's
/// own logic time; anything else is refused.
#[test]
fn planted_cost_parses_a_duration_or_a_percentage() {
    use lpg_bench::run::{PlantedCost, parse_planted_cost};
    use std::time::Duration;
    assert_eq!(
        parse_planted_cost("5ms").unwrap(),
        PlantedCost::Absolute(Duration::from_millis(5))
    );
    assert_eq!(parse_planted_cost("10%").unwrap(), PlantedCost::Share(0.1));
    assert_eq!(
        parse_planted_cost(" 0 % ").unwrap(),
        PlantedCost::Share(0.0)
    );
    for bad in ["-1%", "x%", "inf%", "NaN%", "5 apples"] {
        assert!(parse_planted_cost(bad).is_err(), "{bad} must be refused");
    }
}

/// rmp #129: a relative planted cost adds its share of each run's own
/// logic time to the planted task only, inside the measured interval.
/// `Busy` spins 50 ms, so with 20 % each of its runs lasts at least 60 ms
/// and with 100 % at least 100 ms; `Count`, unplanted, stays instant.
#[test]
fn relative_planted_cost_adds_its_share_to_the_planted_task_only() {
    use crate::support::{run, stats_of};
    for (pct, floor_ms) in [(20u64, 60u64), (100, 100)] {
        let text = format!(
            "print.props=false\nlog.step=0\nplanted.task=Busy\nplanted.cost={pct}%\n\
             {{ \"B\" Busy }} : 3\n{{ \"C\" Count }} : 3\n"
        );
        let (b, _, _) = run(&text, 1);
        let busy = stats_of(&b, "Busy");
        assert_eq!(busy.len(), 3);
        for s in &busy {
            assert!(
                s.elapsed_ns >= floor_ms * 1_000_000,
                "{pct} %: a planted Busy run took {} ns, under {floor_ms} ms",
                s.elapsed_ns
            );
        }
        for s in stats_of(&b, "Count") {
            assert!(
                s.elapsed_ns < 5_000_000,
                "{pct} %: the unplanted Count took {} ns",
                s.elapsed_ns
            );
        }
    }
}

/// rmp #518: the harness copy holds every file that its sources embed.
/// `compare3/known-differences.json` was missing, and every comparison
/// failed at its build.
#[test]
fn harness_copy_holds_every_embedded_file() {
    fn check(dir: &Path, seen: &mut usize) {
        for e in std::fs::read_dir(dir).unwrap() {
            let path = e.unwrap().path();
            if path.is_dir() {
                check(&path, seen);
            } else if path.extension().is_some_and(|x| x == "rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                for rest in text.split("include_str!(\"").skip(1) {
                    let file = dir.join(rest.split('"').next().unwrap());
                    assert!(
                        file.is_file(),
                        "{} embeds {}",
                        path.display(),
                        file.display()
                    );
                    *seen += 1;
                }
            }
        }
    }
    let from = Path::new(env!("CARGO_MANIFEST_DIR"));
    let tree = from.join("../..").canonicalize().unwrap();
    let to = Scratch::results("b121-harness-embedded");
    let copy = to.path().join("lpg-bench");
    lpg_bench::compare::copy_harness(from, &copy, &tree).expect("copy the harness");
    let mut seen = 0;
    check(&copy.join("src"), &mut seen);
    assert!(seen >= 2, "found {seen} embedded files");
}

/// rmp #129 FINDING: the harness copy that `compare` builds for each
/// competitor holds every path its manifest names, so that cargo can
/// resolve it: the vendored `mod-alloc` of `[patch.crates-io]` (rmp #217)
/// was missing, and every comparison failed at its build with "patch
/// location ... does not contain packages matching `mod-alloc`". Checks
/// the copy with `cargo metadata --offline`, which resolves the manifest,
/// its patches and its path dependencies without building.
#[test]
fn harness_copy_resolves_its_manifest_and_patches() {
    let from = Path::new(env!("CARGO_MANIFEST_DIR"));
    let tree = from.join("../..").canonicalize().unwrap();
    let to = Scratch::results("b121-harness-copy");
    let copy = to.path().join("lpg-bench");
    lpg_bench::compare::copy_harness(from, &copy, &tree).expect("copy the harness");
    assert!(copy.join("vendor/mod-alloc/Cargo.toml").is_file());
    let out = Command::new(env!("CARGO"))
        .args([
            "metadata",
            "--offline",
            "--format-version",
            "1",
            "--manifest-path",
        ])
        .arg(copy.join("Cargo.toml"))
        .output()
        .expect("run cargo metadata");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let meta: Value = serde_json::from_slice(&out.stdout).unwrap();
    let mod_alloc = meta["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "mod-alloc")
        .expect("mod-alloc resolved");
    assert!(
        mod_alloc["manifest_path"]
            .as_str()
            .unwrap()
            .starts_with(copy.to_str().unwrap()),
        "the patch must resolve to the copy's vendor directory: {}",
        mod_alloc["manifest_path"]
    );
}
