//! Sprint 12 batch D (rmp #284 to #289): exact thread CPU in the probes,
//! the off-CPU share of sequences of parallel blocks, write statements
//! and the graph digest outside the measured window, exact one-sample
//! metric values, and the per-run probe and report costs.

use std::collections::HashMap;
use std::sync::Arc;

use lpg_bench::Benchmark;
use lpg_bench::attrib::{RunShape, structure};
use lpg_bench::probes::metrics::HistDelta;
use lpg_bench::probes::{mono_ns, procfs, rusage, thread_cpu_ns};
use lpg_bench::task::{PerfTask, Registry, TaskCtx, TaskError, TaskSpec};
use serde_json::Value;

use crate::support::{self, Scratch, stats_of};

const P: &str = "print.props=false\nlog.step=0\n";

/// Spins on this thread until `CLOCK_MONOTONIC` has advanced `ns`.
fn spin_ns(ns: u64) {
    let end = mono_ns() + ns;
    let mut x = 0u64;
    while mono_ns() < end {
        x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1));
    }
}

fn median(mut v: Vec<u64>) -> u64 {
    v.sort_unstable();
    v[v.len() / 2]
}

/// rmp #284: a 100 µs busy interval reads at least 90 µs on the thread
/// CPU clock the probes use, and on the process's `getrusage` (user +
/// system): the median of 101 intervals, so that a preempted interval
/// does not decide. `getrusage(RUSAGE_THREAD)`, which the framework
/// sections read before, gave 0 for 354 of 400 such intervals (rmp #283
/// FINDING 2552).
#[test]
fn a_100_us_busy_interval_reads_at_least_90_us() {
    let mut thread = Vec::new();
    let mut process = Vec::new();
    // Separate loops: a `getrusage(RUSAGE_SELF)` call refreshes the
    // calling thread's runtime, which would hide a stale thread reading.
    for _ in 0..101 {
        let c0 = thread_cpu_ns();
        spin_ns(100_000);
        thread.push(thread_cpu_ns() - c0);
    }
    for _ in 0..101 {
        let r0 = rusage::read().unwrap();
        spin_ns(100_000);
        let d = rusage::read().unwrap().since(&r0);
        process.push(u64::try_from(d.user_us + d.sys_us).unwrap() * 1000);
    }
    let (t, p) = (median(thread), median(process));
    assert!(t >= 90_000, "thread CPU clock: median {t} ns");
    assert!(p >= 90_000, "process getrusage: median {p} ns");
}

/// A task whose `setup` (framework work, before its window) spins 100 µs.
#[derive(Clone)]
struct SpinSetup;

impl PerfTask for SpinSetup {
    fn setup(&mut self, _: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        spin_ns(100_000);
        Ok(())
    }

    fn do_logic(&mut self, _: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        Ok(1)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

/// rmp #284: the framework sections of each run read their thread CPU
/// exactly: a run whose `setup` spins 100 µs shows at least 90 µs of
/// framework thread CPU per run (median of 101 runs), in the report
/// header's figure and in the sequence's `fwkCPU`.
#[test]
fn framework_sections_read_the_thread_cpu_of_a_100_us_setup() {
    let mut reg = Registry::builtin();
    reg.register("SpinSetup", |s: &TaskSpec| {
        lpg_bench::task::no_params(s)?;
        Ok(Box::new(SpinSetup) as Box<dyn PerfTask>)
    });
    let mut b = Benchmark::from_text(
        &format!("{P}{{ \"S\" SpinSetup }} : 101\n"),
        &[],
        &reg,
        support::opts(1),
    )
    .unwrap();
    b.execute().unwrap();
    let fr = b.run_data().framework_runs();
    let (elapsed, cpu) = fr.median();
    assert!(
        cpu >= 90_000,
        "median framework thread CPU {cpu} ns per run"
    );
    assert!(elapsed >= 100_000, "median framework elapsed {elapsed} ns");
    let text = fr.text();
    assert!(text.contains("CLOCK_THREAD_CPUTIME_ID"), "{text}");
    drop(fr);
    let s = &stats_of(&b, "S_101")[0];
    let f = s.resources.framework.as_ref().unwrap();
    assert_eq!(f.runs, 101);
    assert!(f.cpu_ns >= 101 * 50_000, "{f:?}");
}

fn shape(thread: &str, depth: usize, start: u64, end: u64) -> RunShape {
    RunShape {
        thread: thread.to_owned(),
        depth,
        mono_start_ns: start,
        mono_end_ns: end,
    }
}

/// rmp #285: a run's thread time counts each framework thread it started
/// once, for that thread's lifetime (first run start to last run end), at
/// any depth, and leaves out the time each thread waits for the clones of
/// its own parallel blocks (coordinator decision: clones only): two
/// parallel blocks of widths 2 and 4 in a row, one clone running a
/// parallel block of its own inside a task.
#[test]
fn structure_sums_the_lifetimes_of_started_threads() {
    let stats = vec![
        shape("0", 0, 0, 1000),
        // Block 1, width 2.
        shape("0", 1, 10, 400),
        shape("0.1.0", 1, 20, 300),
        shape("0.1.0", 1, 300, 350),
        shape("0.1.1", 1, 15, 390),
        // Block 2, width 4; clone 0.2.0 runs, inside a sequence, a block
        // of width 1.
        shape("0", 1, 450, 990),
        shape("0.2.0", 1, 460, 900),
        shape("0.2.0", 2, 465, 890),
        shape("0.2.0.1.0", 1, 470, 880),
        shape("0.2.1", 1, 455, 700),
        shape("0.2.2", 1, 500, 980),
        shape("0.2.3", 1, 452, 600),
    ];
    let s = structure(&stats);
    // Each thread's span less its waits: 0.2.0 waits 890 - 465 = 425.
    let b1 = (350 - 20) + (390 - 15);
    let b2 = (900 - 460 - 425) + (880 - 470) + (700 - 455) + (980 - 500) + (600 - 452);
    let own = |k: usize| stats[k].mono_end_ns - stats[k].mono_start_ns - s[k].wait_ns;
    assert_eq!(
        (s[0].wait_ns, s[0].descendant_ns),
        (390 + 540, b1 + b2),
        "root"
    );
    assert_eq!(
        (own(1), s[1].descendant_ns),
        (0, b1),
        "block 1: its clones only"
    );
    assert_eq!(
        (own(5), s[5].descendant_ns),
        (0, b2),
        "block 2: its clones only"
    );
    assert_eq!(
        (own(6), s[6].descendant_ns),
        (440 - 425, 880 - 470),
        "clone 0.2.0"
    );
    assert_eq!(
        (own(7), s[7].descendant_ns),
        (0, 880 - 470),
        "the clone's block"
    );
    assert_eq!((own(2), s[2].descendant_ns), (300 - 20, 0), "a task");
    // The thread counts are the direct children, as before.
    assert_eq!((s[1].threads, s[5].threads, s[7].threads), (2, 4, 1));
    // The root: 70 ns of its own outside its blocks and 2003 ns of its
    // threads; elapsed × every child thread gave 1000 × 6 = 6000 ns.
    assert_eq!(own(0) + s[0].descendant_ns, 2073);
}

/// rmp #285: the root sequence's thread time, behind its off-CPU share,
/// equals its elapsed time outside its parallel blocks plus the lifetimes
/// of its clone threads, computed independently from the task runs: two
/// parallel blocks of different widths in a row; and each block's thread
/// time is its clones' lifetimes only.
#[test]
fn the_root_thread_time_of_two_parallel_blocks_is_the_thread_lifetimes() {
    let (b, _, _) = support::run(
        &format!("{P}[ \"A\" {{ Count }} : 3 ] : 2\n[ \"B\" {{ Count }} : 2 ] : 4\n"),
        1,
    );
    let all = b.run_data().points().task_stats();
    let root = all.iter().find(|s| s.depth == 0).unwrap();
    let mut spans: HashMap<&str, (u64, u64)> = HashMap::new();
    for s in all.iter().filter(|s| s.thread.starts_with("0.")) {
        let e = spans
            .entry(s.thread.as_str())
            .or_insert((s.mono_start_ns, s.mono_end_ns));
        e.0 = e.0.min(s.mono_start_ns);
        e.1 = e.1.max(s.mono_end_ns);
    }
    assert_eq!(spans.len(), 6, "{spans:?}");
    // Clones only: the root's own thread waits inside its two parallel
    // blocks (its depth-1 runs on thread 0), which is not thread time.
    let blocks: u64 = all
        .iter()
        .filter(|s| s.thread == "0" && s.depth == 1)
        .map(|s| s.elapsed_ns)
        .sum();
    assert_eq!(
        all.iter()
            .filter(|s| s.thread == "0" && s.depth == 1)
            .count(),
        2
    );
    let expected = root.elapsed_ns - blocks + spans.values().map(|(a, z)| z - a).sum::<u64>();
    let panels = lpg_bench::attrib::panels(b.run_data()).unwrap();
    let p = panels.iter().find(|p| p.name == root.name).unwrap();
    assert_eq!(p.thread_ns, expected);
    for (name, prefix) in [("A_2_Par", "0.1."), ("B_4_Par", "0.2.")] {
        let clones: u64 = spans
            .iter()
            .filter(|(t, _)| t.starts_with(prefix))
            .map(|(_, (a, z))| z - a)
            .sum();
        let p = panels.iter().find(|p| p.name == name).unwrap();
        assert_eq!(p.thread_ns, clones, "{name}");
    }
    let cpu = root.resources.cpu.as_ref().unwrap();
    let off = lpg_bench::attrib::off_cpu_share(cpu.user_us + cpu.sys_us, p.thread_ns).unwrap();
    #[allow(clippy::cast_precision_loss)]
    let independent = 1.0 - (cpu.user_us + cpu.sys_us) as f64 * 1e3 / expected as f64;
    assert!((off - independent).abs() < 1e-12, "{off} vs {independent}");
}

/// rmp #286: the write tasks run statements built in `setup`, never in
/// measured code: every transaction's statements of `AddNodes`,
/// `UpdateProps` and `SetLabel` are built while the thread counts as the
/// framework (`statement_builds`; nextest runs each test in its own
/// process, so the counts are this test's); the records each run reports
/// and the graph they leave are those of the batches (200 nodes in 4 runs
/// of 50, transactions of 10).
#[test]
fn write_tasks_write_their_batches_from_statements_built_in_setup() {
    let work = Scratch::ram("d1-writes");
    let text = format!(
        "{}tx.size=10\nbatch.size=50\nsynthetic.edges=0\nsynthetic.nodes=200\nsource.forever=false\n\
         ResetSystemErase\nCreateDatabase\n{{ \"W\" AddNodes }} : 4\nGraphDigest\nResetInputs\n\
         {{ \"U\" UpdateProps(prop=w, key=id, type=int) }} : 4\nResetInputs\n\
         {{ \"L\" SetLabel(label=Hot, key=id) }} : 4\nCloseDatabase\n",
        support::synthetic(200, 0)
    );
    let mut b = Benchmark::from_text(
        &text,
        &[],
        &Registry::builtin(),
        support::opts_in(1, work.path()),
    )
    .unwrap();
    b.execute().unwrap();
    let runs = stats_of(&b, "AddNodes");
    assert_eq!(runs.len(), 4);
    assert!(runs.iter().all(|s| s.records == 50), "{runs:?}");
    let checks = b.run_data().checks();
    let d = checks
        .iter()
        .find(|(k, _)| k.starts_with("graph digest at line"))
        .map(|(_, v)| v.clone())
        .unwrap();
    assert!(d.contains("nodes=200 edges=0"), "{d}");
    // 3 tasks × 4 runs × 5 transactions of 10 nodes.
    let (built, in_measured) = lpg_bench::tasks::ingest::statement_builds();
    assert_eq!(built, 60, "transactions' statements built");
    assert_eq!(in_measured, 0, "statements built inside measured code");
    // rmp #293: and their parameters are moved from the copy made in
    // `setup`, never cloned (one writer: no retry).
    let (copied, moved, cloned, cloned_in) = lpg_bench::tasks::ingest::parameter_uses();
    assert!(copied >= 60, "{copied}");
    assert_eq!((moved, cloned, cloned_in), (copied, 0, 0));
}

/// rmp #287: `GraphDigest` measures lpg's export alone, into a sink that
/// discards its bytes: the run records the bytes lpg wrote, the digest is
/// made after the window from a second export and equals the digest of
/// the loaded graph, and the report says what the row measures.
#[test]
fn graph_digest_measures_the_export_and_digests_outside_the_window() {
    let work = Scratch::ram("d1-digest");
    let text = format!(
        "{}ResetSystemErase\nCreateDatabase\nBulkImport\nGraphDigest\nRepSumByName\nCloseDatabase\n",
        support::synthetic(300, 600)
    );
    let mut b = Benchmark::from_text(
        &text,
        &[],
        &Registry::builtin(),
        support::opts_in(1, work.path()),
    )
    .unwrap();
    b.execute().unwrap();
    let checks = b.run_data().checks();
    let digest = |prefix: &str| {
        checks
            .iter()
            .find(|(k, _)| k.starts_with(prefix))
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| panic!("no check {prefix}: {checks:?}"))
    };
    assert_eq!(
        digest("graph digest at line"),
        digest("graph digest after loading"),
        "the digest of the export after the window is the loaded graph's"
    );
    let mut recs = b.run_data().points().records();
    let mut bytes = None;
    for r in recs.by_ref() {
        if r.stats.name == "GraphDigest" {
            bytes = r
                .extras
                .as_ref()
                .and_then(|e| e.extras.figures.get("export_bytes").copied());
        }
    }
    recs.finish().unwrap();
    let bytes = bytes.expect("GraphDigest records export_bytes");
    assert!(
        bytes > 300.0 * 10.0,
        "{bytes} bytes for 300 nodes and 600 edges"
    );
    let all = b.run_data().points().task_stats();
    let r = lpg_bench::report::compute(lpg_bench::report::Kind::SumByName, None, &all);
    let text = lpg_bench::report::render(&r, b.run_data());
    assert!(
        text.contains("GraphDigest: lpg's JSON Lines export"),
        "{text}"
    );
}

/// rmp #287: a discarding location takes an export's writes and keeps no
/// byte: the count of bytes is the export's, and it has no digest.
#[test]
fn a_discarding_sink_counts_and_keeps_nothing() {
    let dir = Scratch::ram("d1-discard");
    let loc = dir.path().join("never-created");
    let sink = lpg_bench::digest::ExportSink::register_discarding(&loc, "graph.jsonl");
    let st = lpg_bench::digest::SinkStorage::wrap(Arc::new(lpg::storage::FsStorage));
    let f = st.create(&loc.join("graph.jsonl.tmp")).unwrap();
    f.write_at(b"{\"type\":\"node\"}\n", 0).unwrap();
    f.write_at(b"{\"type\":\"node\"}\n", 16).unwrap();
    f.sync_data().unwrap();
    st.rename_noreplace(&loc.join("graph.jsonl.tmp"), &loc.join("graph.jsonl"))
        .unwrap();
    st.sync_dir(&loc).unwrap();
    assert!(!loc.exists(), "nothing is written to the file system");
    assert_eq!(sink.discarded().unwrap(), 32);
    let other = lpg_bench::digest::ExportSink::register_discarding(&loc, "graph.jsonl");
    assert!(
        other.finish().is_err(),
        "a discarding location has no digest"
    );
}

/// rmp #288: a histogram delta prints the exact value when it determines
/// it: one sample of 131 072 prints 131072 (its bucket's top is 131 199);
/// two samples that are both 131 072 too; two different samples of one
/// bucket print the bucket's value as `HdrHistogram` does, within the
/// exact smallest and largest sample (rmp #292).
#[test]
fn one_sample_metrics_print_the_exact_value() {
    let mut one = HistDelta::default();
    one.record(131_072);
    assert_eq!(one.value_at_quantile(0.5), 131_199, "the bucket's top");
    assert_eq!(one.exact_value(), Some(131_072));
    assert_eq!(
        (one.quantile(0.5), one.quantile(0.99), one.largest()),
        (131_072, 131_072, 131_072)
    );
    let mut two = one.clone();
    two.record(131_072);
    assert_eq!(two.quantile(0.5), 131_072);
    let mut top = HistDelta::default();
    top.record(131_199);
    top.record(131_199);
    assert_eq!(top.exact_value(), Some(131_199));
    let mut mixed = HistDelta::default();
    mixed.record(131_072);
    mixed.record(131_100);
    assert_eq!(mixed.exact_value(), None);
    assert_eq!(mixed.value_at_quantile(0.5), 131_199);
    assert_eq!(mixed.quantile(0.5), 131_100, "rmp #292: the exact largest");
    let mut far = HistDelta::default();
    far.record(10);
    far.record(1_000_000);
    assert_eq!(far.exact_value(), None);
}

/// rmp #288: the results file and the report print a one-sample metric's
/// exact value.
#[test]
fn a_run_with_one_metric_sample_prints_it_exactly() {
    let mut s = lpg_bench::stats::TaskStats {
        name: "M".into(),
        depth: 0,
        line: 1,
        thread: "0".into(),
        tid: 1,
        run_num: 1,
        round: Some(0),
        start_ns: 1,
        mono_start_ns: 1,
        mono_end_ns: 2,
        elapsed_ns: 1,
        parallel_tasks: 0,
        records: 1,
        num_runs: 1,
        elapsed: lpg_bench::stats::Welford::of(1.0),
        counts_by_time: None,
        resources: lpg_bench::probes::Resources::default(),
        shared: false,
        needs_batching: false,
        outcome: lpg_bench::stats::Outcome::Ok,
        failed: 0,
        label: None,
    };
    let mut h = HistDelta::default();
    h.record(131_072);
    s.resources.metrics.insert(
        "algorithm.compute.peak_bytes".to_owned(),
        lpg_bench::probes::metrics::MetricDelta::Histogram(h),
    );
    let j = lpg_bench::results::stats_json(&s);
    let m = &j["resources"]["metrics"]["algorithm.compute.peak_bytes"];
    assert_eq!(
        (m["p50"].as_u64(), m["p99"].as_u64(), m["max"].as_u64()),
        (Some(131_072), Some(131_072), Some(131_072)),
        "{m}"
    );
}

/// rmp #289: the kept `/proc` descriptors read the values of now: the
/// thread count after a thread starts, and the same text as a fresh open.
#[test]
fn kept_proc_descriptors_read_current_values() {
    let before = procfs::memory().unwrap();
    let io0 = procfs::io().unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let h = std::thread::spawn(move || rx.recv().ok());
    let during = procfs::memory().unwrap();
    assert_eq!(during.threads, before.threads + 1, "{before:?} {during:?}");
    let fresh =
        procfs::parse_status(&std::fs::read_to_string("/proc/self/status").unwrap()).unwrap();
    assert_eq!(fresh.threads, during.threads);
    tx.send(()).unwrap();
    h.join().unwrap();
    // `read_to_string` above read the file: `rchar` grew, seen through the
    // kept descriptor.
    let io1 = procfs::io().unwrap();
    assert!(io1.rchar > io0.rchar, "{io0:?} {io1:?}");
}

/// rmp #289: the report lines are written once, in the compact form (one
/// run's row refers to its `task_stat` line), and every reader of the
/// expanded file sees the report the run kept, figure for figure; the
/// file is smaller than with full report lines.
#[test]
fn compact_report_lines_read_back_as_the_full_reports() {
    let (b, _, _) = support::run(
        &format!("{P}{{ \"S\" Count CountB {{ \"T\" Count }} : 2 }} : 3\nRepSumByName\nRepAll\n"),
        1,
    );
    let full: Vec<Value> = b
        .run_data()
        .reports()
        .into_iter()
        .filter(|r| r["type"] == "report")
        .collect();
    assert_eq!(full.len(), 2);
    let dir = Scratch::results("d1-reports");
    let header = serde_json::json!({ "type": "run", "reasons": lpg_bench::results::reasons_json(b.run_data()) });
    let end = serde_json::json!({ "type": "end" });
    let path = lpg_bench::results::write(dir.path(), b.run_data(), &header, &end).unwrap();
    assert!(
        b.run_data().reports().is_empty(),
        "written once, then taken"
    );
    let raw = lpg_bench::results::read(&path).unwrap();
    let compact: Vec<&Value> = raw.iter().filter(|l| l["type"] == "report").collect();
    let refs = compact
        .iter()
        .flat_map(|r| r["rows"].as_array().unwrap())
        .filter(|row| row["stats"]["run_ref"].is_u64())
        .count();
    assert!(refs > 0, "{compact:?}");
    let expanded: Vec<Value> = lpg_bench::results::read_expanded(&path)
        .unwrap()
        .into_iter()
        .filter(|l| l["type"] == "report")
        .collect();
    assert_eq!(expanded, full);
    let compact_bytes: usize = compact.iter().map(|v| v.to_string().len()).sum();
    let full_bytes: usize = full.iter().map(|v| v.to_string().len()).sum();
    assert!(
        compact_bytes < full_bytes,
        "{compact_bytes} >= {full_bytes}"
    );
}

/// rmp #289: a latency histogram line, computed from the distribution's
/// buckets, equals the line made by recording them into an
/// `HdrHistogram`, as the results file did before, with its percentiles
/// at most the exact maximum (rmp #292; a percentile is never below the
/// exact minimum, since it is a bucket's highest equivalent value).
#[test]
fn histogram_lines_equal_those_of_a_recorded_hdrhistogram() {
    use rand::{RngExt as _, SeedableRng as _};
    let mut rng = rand::rngs::ChaCha8Rng::seed_from_u64(289);
    for n in [1usize, 7, 300, 5000] {
        let mut d = lpg_bench::stats::Distribution::default();
        for _ in 0..n {
            d.record(rng.random_range(1..50_000_000_000u64));
        }
        let mut h = hdrhistogram::Histogram::<u64>::new(3).unwrap();
        for &(v, c) in &d.buckets().buckets {
            h.record_n(v, c).unwrap();
        }
        let buckets: Vec<[u64; 2]> = h
            .iter_recorded()
            .map(|v| [v.value_iterated_to(), v.count_at_value()])
            .collect();
        let old = serde_json::json!({
            "type": "histogram", "task": "T", "kind": "service", "unit": "ns",
            "significant_digits": 3, "count": h.len(),
            "p50": h.value_at_quantile(0.5).min(d.max()),
            "p90": h.value_at_quantile(0.9).min(d.max()),
            "p99": h.value_at_quantile(0.99).min(d.max()),
            "p999": h.value_at_quantile(0.999).min(d.max()),
            "max": d.max(), "max_exact": true, "buckets": buckets,
        });
        assert_eq!(
            lpg_bench::results::histogram_json("T", "service", &d),
            old,
            "n {n}"
        );
    }
}
