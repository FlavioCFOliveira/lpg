//! Sprint 12 batch B (rmp #262, #270, #271, #273 in b121, #274, #275,
//! #276): the report and `compare` show each figure as measured, or
//! unavailable with its reason (rmp #259 fidelity audit).

use std::sync::Arc;

use lpg::obs::MetricsSink as _;
use lpg_bench::Benchmark;
use lpg_bench::competition::{
    self, Competitor, InProcess, Metric, ProbeFloor, Report, Sample, Verification, summarize,
};
use lpg_bench::probes::alloc::{AllocDelta, PEAK_BELOW_RESOLUTION, PEAK_RESOLUTION_BYTES};
use lpg_bench::probes::storage::{KindCounts, StorageCounts};
use lpg_bench::probes::{Resources, SHARED_OVERLAP};
use lpg_bench::report::{self, Kind};
use lpg_bench::stats::{Outcome, Points, TaskStats, Welford};
use serde_json::json;

use crate::support::{self, Log, add, stats_of};

const P: &str = "print.props=false\nlog.step=0\n";

fn stat(name: &str, run: u64, elapsed: u64) -> TaskStats {
    TaskStats {
        name: name.into(),
        depth: 0,
        line: 1,
        thread: "0".into(),
        tid: 1,
        run_num: run,
        round: Some(0),
        start_ns: run,
        mono_start_ns: run,
        mono_end_ns: run + elapsed,
        elapsed_ns: elapsed,
        parallel_tasks: 0,
        records: 1,
        num_runs: 1,
        #[allow(clippy::cast_precision_loss)]
        elapsed: Welford::of(elapsed as f64),
        counts_by_time: None,
        resources: Resources::default(),
        shared: false,
        needs_batching: false,
        outcome: Outcome::Ok,
        failed: 0,
        label: None,
    }
}

/// The text of a `RepSumByName` of `stats`, rendered with `b`'s run.
fn render(b: &Benchmark, stats: &[TaskStats]) -> String {
    let r = report::compute(Kind::SumByName, None, stats);
    report::render(&r, b.run_data())
}

/// The cells of the row `name` of a rendered report, by header.
fn cells(text: &str, name: &str) -> Vec<(String, String)> {
    let header: Vec<String> = text
        .lines()
        .find(|l| l.starts_with("Operation"))
        .unwrap()
        .split("   ")
        .map(|c| c.trim().to_owned())
        .filter(|c| !c.is_empty())
        .collect();
    let row = text
        .lines()
        .find(|l| l.split_whitespace().next() == Some(name))
        .unwrap_or_else(|| panic!("no row {name} in {text}"));
    let vals: Vec<String> = row
        .replace(" - ", "   ")
        .split("   ")
        .map(|c| c.trim().to_owned())
        .filter(|c| !c.is_empty())
        .collect();
    header.into_iter().zip(vals).collect()
}

fn cell(text: &str, name: &str, col: &str) -> String {
    cells(text, name)
        .into_iter()
        .find(|(h, _)| h == col)
        .unwrap_or_else(|| panic!("no column {col} in {text}"))
        .1
}

/// rmp #271: a row that aggregates concurrent (shared) runs sums none of
/// their process-wide deltas: every process-wide resource is unavailable
/// with the reason, the framework's per-thread sections and the elapsed
/// figures still add, and the enclosing (non-shared) run keeps its
/// figures. Non-shared runs still add up.
#[test]
fn shared_aggregates_sum_no_process_wide_delta() {
    let (b, _, _) = support::run(&format!("{P}[ Count ] : 4\n"), 1);
    let kids = stats_of(&b, "Count");
    assert_eq!(kids.len(), 4);
    assert!(kids.iter().all(|s| s.shared && s.resources.cpu.is_ok()));
    let r = report::compute(Kind::SumByName, None, &kids);
    let a = r.rows[0].stats.as_ref().unwrap();
    let why = Some(SHARED_OVERLAP);
    assert_eq!(a.resources.cpu.as_ref().err().map(String::as_str), why);
    assert_eq!(a.resources.alloc.as_ref().err().map(String::as_str), why);
    assert_eq!(a.resources.memory.as_ref().err().map(String::as_str), why);
    assert_eq!(a.resources.io.as_ref().err().map(String::as_str), why);
    assert_eq!(a.resources.storage.as_ref().err().map(String::as_str), why);
    assert_eq!(a.resources.hw.as_ref().err().map(String::as_str), why);
    assert_eq!(a.resources.spawns.as_ref().err().map(String::as_str), why);
    assert!(a.resources.overlap && a.resources.metrics.is_empty());
    assert_eq!(a.num_runs, 4);
    assert_eq!(a.elapsed_ns, kids.iter().map(|s| s.elapsed_ns).sum::<u64>());
    let fw: u64 = kids
        .iter()
        .map(|s| s.resources.framework.as_ref().unwrap().sections)
        .sum();
    assert_eq!(a.resources.framework.as_ref().unwrap().sections, fw);

    let all = b.run_data().points().task_stats();
    let text = render(&b, &all);
    for col in ["user[ms]", "alloc[B]", "allocs[#]", "st.ops[#]"] {
        assert_eq!(cell(&text, "Count", col), "n/a", "{col}: {text}");
        assert_ne!(cell(&text, "Par_4", col), "n/a", "{col}: {text}");
    }
    assert_eq!(cell(&text, "Count", "avgPeakUp[B]"), "n/a", "{text}");
    assert!(text.contains(SHARED_OVERLAP), "{text}");

    // Two non-shared runs still add.
    let mut x = stat("X", 0, 10);
    x.resources.cpu = Ok(lpg_bench::probes::rusage::Rusage {
        user_us: 5,
        ..Default::default()
    });
    let mut y = x.clone();
    y.run_num = 1;
    x.add(&y);
    assert_eq!(x.resources.cpu.as_ref().unwrap().user_us, 10);
    assert!(!x.resources.overlap);
}

/// rmp #271: `compare` (and the history, which reads the same samples)
/// compares no process-wide figure of a shared run; its time stays.
#[test]
fn shared_samples_keep_only_their_time() {
    let s = Sample::from_json(&json!({
        "name": "W", "thread": "0", "run": 0, "start_ns": 0, "elapsed_ns": 1000,
        "outcome": "ok", "shared": true,
        "resources": { "cpu": { "user_us": 3, "sys_us": 1 } },
    }))
    .unwrap();
    assert_eq!(s.metrics[&Metric::Time], Ok(1000.0));
    for m in Metric::ALL.into_iter().filter(|m| *m != Metric::Time) {
        assert_eq!(
            s.metrics[&m].as_ref().err().map(String::as_str),
            Some(competition::SHARED_NOT_COMPARED),
            "{m:?}"
        );
    }
}

/// rmp #270: the I/O byte columns and `compare`'s byte metrics are the
/// bytes lpg passed to its `Storage` (exact), not `/proc/self/io`
/// `write_bytes` (whole page-cache folios).
#[test]
fn io_byte_columns_read_the_storage_counters() {
    let (b, _, _) = support::run(&format!("{P}Count\n"), 1);
    let mut s = stat("Io", 0, 1000);
    let mut kinds = [KindCounts::default(); 5];
    kinds[1] = KindCounts {
        reads: 10,
        read_bytes: 81_920,
        writes: 244,
        write_bytes: 18_744_336,
        syncs: 212,
    };
    kinds[2].writes = 1;
    kinds[2].write_bytes = 10_000;
    s.resources.storage = Ok(StorageCounts { kinds, sync_dir: 3 });
    s.resources.io = Ok(lpg_bench::probes::procfs::Io {
        write_bytes: 230_891_520,
        read_bytes: 0,
        ..Default::default()
    });
    let text = render(&b, &[s.clone()]);
    assert_eq!(cell(&text, "Io", "st.write_bytes[B]"), "18754336", "{text}");
    assert_eq!(cell(&text, "Io", "st.read_bytes[B]"), "81920", "{text}");
    assert!(!text.contains("230891520"), "{text}");
    let header = text.lines().find(|l| l.starts_with("Operation")).unwrap();
    assert!(!header.contains("   write_bytes[B]"), "{header}");

    let mut v = lpg_bench::results::stats_json(&s);
    v["type"] = json!("task_stat");
    let sample = Sample::from_json(&v).unwrap();
    assert_eq!(sample.metrics[&Metric::WriteBytes], Ok(18_754_336.0));
    assert_eq!(sample.metrics[&Metric::ReadBytes], Ok(81_920.0));
    assert_eq!(Metric::WriteBytes.name(), "storage_write_bytes");
}

/// rmp #274: each metric column carries what it shows: a counter's
/// increase, a gauge's end value, a histogram's samples and percentiles
/// (the exact value for one sample), and a name lpg never emitted is
/// unavailable with the reason, never 0.
#[test]
fn metric_columns_are_labelled_by_kind() {
    let log = Arc::new(Log::default());
    let mut reg = support::registry(&log);
    add(&mut reg, &log, "Emit", |ctx, _| {
        let m = ctx.run.probes().metrics();
        m.counter("t.c", 3);
        m.gauge("t.g", 7);
        m.histogram("t.h", 5);
        m.histogram("t.h", 9);
        m.histogram("t.one", 12_345);
        Ok(1)
    });
    let mut b = Benchmark::from_text(
        &format!(
            "{P}report.metrics=t.c,t.g,t.h,t.one,no.such.metric\nEmit\n{{ \"Two\" Emit }} : 2\n"
        ),
        &[],
        &reg,
        support::opts(1),
    )
    .unwrap();
    b.execute().unwrap();
    let text = render(&b, &stats_of(&b, "Emit"));
    assert_eq!(cell(&text, "Emit", "t.c[Δ]"), "9", "{text}");
    assert_eq!(cell(&text, "Emit", "t.g[end]"), "7", "{text}");
    assert_eq!(cell(&text, "Emit", "t.h[samples]"), "6", "{text}");
    assert_eq!(cell(&text, "Emit", "t.h[p50]"), "5", "{text}");
    assert_eq!(cell(&text, "Emit", "t.h[p99]"), "9", "{text}");
    assert_eq!(cell(&text, "Emit", "no.such.metric[n/a]"), "n/a", "{text}");
    assert!(
        text.contains(&format!(
            "n/a in no.such.metric[n/a]: {}",
            report::METRIC_NEVER_EMITTED
        )),
        "{text}"
    );
    // One sample: its exact value (the bucket's top is 12 351).
    let first = vec![stats_of(&b, "Emit").remove(0)];
    let one = render(&b, &first);
    assert_eq!(cell(&one, "Emit", "t.one[p50]"), "12345", "{one}");
    assert_eq!(cell(&one, "Emit", "t.one[samples]"), "1", "{one}");
}

/// rmp #274: a hardware counter's cell shows the raw count, with its share
/// on the PMU when the kernel multiplexed it; a counter that never ran is
/// unavailable.
#[test]
fn hardware_cells_show_their_running_share() {
    use lpg_bench::probes::hw::HwValue;
    let v = |count, enabled_ns, running_ns| HwValue {
        count,
        enabled_ns,
        running_ns,
    };
    assert_eq!(
        report::hw_cell(&v(24_313_563_202, 100, 100)).unwrap(),
        "24313563202"
    );
    assert_eq!(
        report::hw_cell(&v(13_621_330_781, 1000, 558)).unwrap(),
        "13621330781 (55.8% on PMU)"
    );
    assert!(report::hw_cell(&v(0, 1000, 0)).is_err());
    assert!(report::hw_cell(&v(0, 0, 0)).is_err());
}

/// rmp #274: the printed maximum of a task's latency is its largest run's
/// elapsed time exactly, not the HdrHistogram bucket's top.
#[test]
fn printed_max_is_the_largest_run() {
    let (b, _, _) = support::run(&format!("{P}{{ \"S\" Count }} : 5\nRepSumByName\n"), 1);
    let max = stats_of(&b, "Count")
        .iter()
        .map(|s| s.elapsed_ns)
        .max()
        .unwrap();
    let text = render(&b, &stats_of(&b, "Count"));
    #[allow(clippy::cast_precision_loss)]
    let want = format!("max={:.3}", max as f64 / 1e3);
    assert!(text.contains(&want), "{want} not in {text}");
    // Large values: HdrHistogram's max is above the sample; ours is it.
    let mut points = Points::default();
    let p = points.mark_start();
    points.mark_end(p, stat("L", 0, 84_173_700), None);
    let mut h = hdrhistogram::Histogram::<u64>::new(3).unwrap();
    h.record(84_173_700).unwrap();
    assert!(h.max() > 84_173_700);
    assert_eq!(points.latency("L").unwrap().service.max(), 84_173_700);
}

/// rmp #262: the compact per-name latency distributions give exactly the
/// percentiles, counts and maximum of an HdrHistogram at 3 significant
/// digits for small and large sample counts, before and after a
/// `ClearStats`, and the archive merges every epoch; unpaced names keep
/// no response samples.
#[test]
fn compact_latency_percentiles_equal_hdrhistogram() {
    use rand::{RngExt as _, SeedableRng as _};
    let mut rng = rand::rngs::ChaCha8Rng::seed_from_u64(262);
    for n in [1u64, 2, 3, 10, 255, 256, 257, 1000, 5000] {
        let mut points = Points::default();
        let mut current = hdrhistogram::Histogram::<u64>::new(3).unwrap();
        let mut all = current.clone();
        for i in 0..2 * n {
            if i == n {
                points.clear();
                current.reset();
            }
            let v = rng.random_range(1..50_000_000_000u64);
            let p = points.mark_start();
            points.mark_end(p, stat("T", i, v), None);
            current.record(v).unwrap();
            all.record(v).unwrap();
        }
        let l = points.latency("T").unwrap();
        let archive = points.latency_archive();
        let a = &archive["T"];
        for q in [0.0, 0.5, 0.9, 0.99, 0.999, 1.0] {
            assert_eq!(
                l.service.value_at_quantile(q),
                current.value_at_quantile(q),
                "n {n} q {q}"
            );
            assert_eq!(
                a.service.value_at_quantile(q),
                all.value_at_quantile(q),
                "archive n {n} q {q}"
            );
        }
        assert_eq!((l.service.len(), a.service.len()), (n, 2 * n));
        assert!(l.response.is_empty() && a.response.is_empty());
        let j = lpg_bench::results::histogram_json("T", "service", &a.service);
        let back = lpg_bench::results::histogram_from_json(&j).unwrap();
        for q in [0.5, 0.99, 1.0] {
            assert_eq!(back.value_at_quantile(q), all.value_at_quantile(q));
        }
    }
}

/// rmp #275, #277: below the allocator's counting resolution (4 KiB per
/// stripe that counted an allocation or free in the window) a run's peak
/// above its start is unavailable with the reason, never 0; at or above
/// it, it is the measured value. One counting stripe is exact at any size,
/// and an idle thread does not count.
#[test]
fn peak_above_start_below_the_resolution_is_unavailable() {
    assert_eq!(PEAK_RESOLUTION_BYTES, 4 << 10, "the reasons say 4 KiB");
    let delta = |peak_above: u64| AllocDelta {
        start_bytes: 1 << 20,
        peak_bytes: (1 << 20) + peak_above,
        peak_available: true,
        ..AllocDelta::default()
    };
    let mut a = delta(6_000);
    a.set_resolution(Some(17));
    assert_eq!(a.peak_resolution_bytes(), 17 * (4 << 10));
    assert_eq!(
        a.peak_above_start_measured().err().as_deref(),
        Some(PEAK_BELOW_RESOLUTION)
    );
    let mut a = delta(6_000);
    a.set_resolution(Some(1));
    assert_eq!(a.peak_above_start_measured(), Ok(6_000));
    let mut a = delta(2 << 20);
    a.set_resolution(Some(17));
    assert_eq!(a.peak_above_start_measured(), Ok(2 << 20));
    let mut a = delta(2 << 20);
    a.set_resolution(None);
    assert!(a.peak_above_start_measured().is_err());
    // An aggregate is unavailable when any of its runs is.
    let mut x = delta(2 << 20);
    x.set_resolution(Some(2));
    let mut y = delta(100);
    y.set_resolution(Some(2));
    x.add(&y);
    assert_eq!(x.peak_unresolved_runs, 1);
    assert!(x.peak_above_start_measured().is_err());

    // Real windows: a second thread is alive but idle, so K = 1 and the
    // small peak is measured exactly.
    const BIG: usize = 8 << 20;
    let log = Arc::new(Log::default());
    let mut reg = support::registry(&log);
    add(&mut reg, &log, "Small", |_, _| {
        let v: Vec<u8> = Vec::with_capacity(6_000);
        std::hint::black_box(&v);
        Ok(1)
    });
    add(&mut reg, &log, "Big", |_, _| {
        let v: Vec<u8> = Vec::with_capacity(BIG);
        std::hint::black_box(&v);
        Ok(1)
    });
    let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
    let idle = std::thread::spawn(move || stop_rx.recv());
    let mut b =
        Benchmark::from_text(&format!("{P}Small\nBig\n"), &[], &reg, support::opts(1)).unwrap();
    b.execute().unwrap();
    drop(stop_tx);
    let _ = idle.join();
    let small = &stats_of(&b, "Small")[0];
    let sa = small.resources.alloc.as_ref().unwrap();
    assert_eq!(sa.peak_stripes, 1, "{sa:?}");
    // The window holds the task's 6 000 B buffer plus the small blocks of
    // the task call itself, all on one stripe: the peak is exact and at
    // least the buffer.
    let sp = sa.peak_above_start_measured().unwrap();
    assert!((6_000..6_000 + 4096).contains(&sp), "{sa:?}");
    let big = &stats_of(&b, "Big")[0];
    let ba = big.resources.alloc.as_ref().unwrap();
    let p = ba.peak_above_start_measured().unwrap();
    assert!(p >= BIG as u64 && p <= BIG as u64 + 4096, "{ba:?}");
    let text = render(&b, &[small.clone(), big.clone()]);
    assert_eq!(
        cell(&text, "Small", "avgPeakUp[B]"),
        sp.to_string(),
        "{text}"
    );
    assert_eq!(cell(&text, "Big", "avgPeakUp[B]"), p.to_string(), "{text}");
}

fn competitor(name: &str, cpu_us: f64, elapsed_ns: u64) -> Competitor {
    let params = InProcess {
        warmup_ns: 0,
        warm_skip: 0,
        slow_skip_pct: 0.0,
    };
    let mut summaries = Vec::new();
    for it in 0..3u64 {
        let mut v = Vec::new();
        for (k, (task, cpu, el)) in [
            ("CloseSession", cpu_us, elapsed_ns),
            ("Big", 5_000.0, 10_000_000),
        ]
        .into_iter()
        .enumerate()
        {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let user = (cpu + it as f64) as u64;
            v.push(
                Sample::from_json(&json!({
                    "name": task, "thread": "0", "run": k, "start_ns": k * 100,
                    "elapsed_ns": el + it * 7, "outcome": "ok",
                    "resources": { "cpu": { "user_us": user, "sys_us": 0 } },
                }))
                .unwrap(),
            );
        }
        summaries.push(summarize(&v, &params));
    }
    let header =
        json!({ "calibration": { "empty_interval_ns": 50, "residual": { "cpu_us": 15 } } });
    let end = json!({ "framework_between_runs": { "runs": 100,
        "elapsed_ns": { "p50": 250_000 }, "cpu_ns": { "p50": 237_400 } } });
    Competitor {
        name: name.into(),
        spec: ".".into(),
        build: json!({}),
        sets: Vec::new(),
        params,
        summaries,
        warnings: Default::default(),
        tmpfs: false,
        commits: Default::default(),
        probes: vec![ProbeFloor::of(&header, &end); 3],
    }
}

/// rmp #276: `compare` applies `run`'s probe guards from each process's
/// calibration: a time shorter than 100 empty probe intervals and a CPU
/// figure below 100 × the probe residual are not tested, with the reason;
/// longer tasks are tested; the header prints the probe residual line.
#[test]
fn compare_guards_figures_made_of_probe_residue() {
    let b = competitor("baseline", 26.0, 1_400);
    let c = competitor("candidate", 23.0, 1_300);
    let rows = competition::rows(&b, &c);
    let row = |k: &str, m: Metric| {
        rows.iter()
            .find(|r| r.key == k && r.metric == m)
            .unwrap()
            .comparison
            .clone()
            .unwrap()
    };
    let cpu = row("CloseSession", Metric::Cpu);
    let why = cpu.tested.clone().unwrap_err();
    assert!(why.contains("CPU below 100 × the probe residual"), "{why}");
    assert!(!cpu.significant && cpu.verdict().starts_with("not tested"));
    let time = row("CloseSession", Metric::Time);
    let why = time.tested.clone().unwrap_err();
    assert!(
        why.contains("shorter than 100 empty probe intervals"),
        "{why}"
    );
    assert!(row("Big", Metric::Time).tested.is_ok());
    assert!(row("Big", Metric::Cpu).tested.is_ok());
    // Guards on the floor values alone.
    let f = &b.probes;
    assert!(competition::probe_guard(Metric::Time, 4_999.0, "b", f).is_err());
    assert!(competition::probe_guard(Metric::Time, 5_000.0, "b", f).is_ok());
    assert!(competition::probe_guard(Metric::Cpu, 1_499.0, "b", f).is_err());
    assert!(competition::probe_guard(Metric::Cpu, 1_500.0, "b", f).is_ok());
    assert!(competition::probe_guard(Metric::HeapBytes, 1.0, "b", f).is_ok());

    let report = Report {
        id: "x".into(),
        alg: "a.alg".into(),
        done: 3,
        iterations: 3,
        static_seed: "0x1".into(),
        seeds: Vec::new(),
        cold: false,
        sets: Vec::new(),
        competitors: [b, c],
        verification: Verification::default(),
    };
    let text = report.text();
    assert!(
        text.contains(
            "baseline: probe overhead inside each run (calibration medians, range over 3 \
             processes): empty interval 50 ns, residual CPU 15 µs; framework between runs \
             (measured, rmp #272): median 250000 ns elapsed, 237400 ns CPU per run (the \
             process's CPU in serial sections, rmp #291)"
        ),
        "{text}"
    );
    // rmp #304: a results file without the edge calibration says so.
    assert!(
        text.contains(
            "framework CPU in no section per window edge read with two clocks (calibrated, \
             rmp #304): n/a: the results file has no calibration clock_edge_ns (rmp #304)"
        ),
        "{text}"
    );
    // rmp #294: the header states what the CPU figures hold of the
    // metrics sink.
    assert!(text.contains(lpg_bench::report::METRICS_SINK_CPU), "{text}");
    assert!(
        !text.contains("IMPROVEMENT (lower cost): CloseSession cpu_us"),
        "{text}"
    );
}
