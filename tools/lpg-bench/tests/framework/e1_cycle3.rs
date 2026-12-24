//! Sprint 12 batch E (rmp #291 to #294): framework work that runs on
//! threads the framework does not own is the framework's, percentiles stay
//! within the exact bounds, write parameters are copied in `setup`, and
//! the CPU legends state the metrics sink.

use lpg_bench::Benchmark;
use lpg_bench::probes::metrics::HistDelta;
use lpg_bench::stats::{Distribution, Outcome, TaskStats, Welford};
use lpg_bench::task::{PerfTask, Registry, TaskCtx, TaskError, TaskSpec};

use crate::support::{self, Scratch, stats_of};

const P: &str = "print.props=false\nlog.step=0\n";
/// Blocks each helper thread allocates.
const K: u64 = 500;
/// CPU each helper thread spins in `Spin*` tasks, ns.
const SPIN: u64 = 20_000_000;

/// Starts a plain thread (not the framework's, as lpg's threads are not)
/// that allocates [`K`] blocks and spins `spin_ns` of its own CPU, and
/// waits for it.
fn off_thread(spin_ns: u64) {
    std::thread::spawn(move || {
        let mut v = Vec::new();
        for i in 0..K {
            v.push(std::hint::black_box(vec![0u8; 64 + (i as usize % 7)]));
        }
        drop(v);
        let c0 = lpg_bench::probes::thread_cpu_ns();
        let mut x = 0u64;
        while lpg_bench::probes::thread_cpu_ns() - c0 < spin_ns {
            x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1));
        }
    })
    .join()
    .unwrap();
}

/// A task whose set-up, tear-down and release each run work on a thread
/// the framework does not own, as `GraphDigest`'s second export and a
/// micro benchmark's `prepare` run lpg's threads; its logic allocates one
/// block.
#[derive(Clone)]
struct OffThread {
    spin_ns: u64,
}

impl PerfTask for OffThread {
    fn setup(&mut self, _: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        off_thread(self.spin_ns);
        Ok(())
    }

    fn do_logic(&mut self, _: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        std::hint::black_box(vec![0u8; 4096]);
        Ok(1)
    }

    fn tear_down(&mut self, _: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        off_thread(self.spin_ns);
        Ok(())
    }

    fn close(&mut self) {
        off_thread(0);
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

fn registry() -> Registry {
    let mut r = Registry::builtin();
    for (name, spin_ns) in [("Spin", SPIN), ("Quick", 0)] {
        r.register(name, move |s: &TaskSpec| {
            lpg_bench::task::no_params(s)?;
            Ok(Box::new(OffThread { spin_ns }) as Box<dyn PerfTask>)
        });
    }
    r
}

fn run(text: &str) -> Benchmark {
    let mut b = Benchmark::from_text(text, &[], &registry(), support::opts(1)).unwrap();
    b.execute().unwrap();
    b
}

/// rmp #291: in serial sections, the work a task's set-up, tear-down and
/// release run on threads the framework does not own counts as the
/// framework's: a sequence's measured allocations are exactly its
/// children's, the helper threads' blocks are in its `fwkAlloc`, its
/// `fwkCPU` holds the helper threads' CPU (the process's CPU clock), and
/// the release of its tasks is one more section.
#[test]
fn serial_sections_count_the_work_of_other_threads_as_the_frameworks() {
    let b = run(&format!("{P}{{ \"S\" Spin }} : 3\n"));
    let kids = stats_of(&b, "Spin");
    assert_eq!(kids.len(), 3);
    let (mut count, mut bytes) = (0, 0);
    for k in &kids {
        let a = k.resources.alloc.as_ref().unwrap();
        count += a.count;
        bytes += a.bytes;
    }
    let s = &stats_of(&b, "S_3")[0];
    let a = s.resources.alloc.as_ref().unwrap();
    assert_eq!((a.count, a.bytes), (count, bytes), "{a:?}");
    // Two helper threads per run (set-up, tear-down) and one release.
    assert!(a.framework_count >= 7 * K, "{a:?}");
    let f = s.resources.framework.as_ref().unwrap();
    assert_eq!(
        (f.runs, f.sections, f.concurrent_sections),
        (3, 7, 0),
        "{f:?}"
    );
    // 6 helper threads spun SPIN each, inside the sequence's sections.
    assert!(f.cpu_ns >= 6 * SPIN, "{f:?}");
    let fr = b.run_data().framework_runs();
    let (_, cpu) = fr.median();
    assert!(cpu >= 2 * SPIN, "median framework CPU {cpu} ns per run");
    assert!(
        fr.text().contains("CLOCK_PROCESS_CPUTIME_ID"),
        "{}",
        fr.text()
    );
}

/// rmp #291: a section that runs while measured code can run on another
/// thread (the clones of a parallel block) keeps the per-thread rule: its
/// helper threads' blocks count as measured code in the enclosing
/// windows, the sections are counted as concurrent, and the report labels
/// the rows (`fwkConcurrent`) and says what it means.
#[test]
fn concurrent_sections_keep_the_thread_rule_and_label_the_rows() {
    let b = run(&format!(
        "{P}{{ \"Outer\" [ \"Par\" Quick Quick ] }}\nRepSumByName\n"
    ));
    let par = &stats_of(&b, "Par")[0];
    let f = par.resources.framework.as_ref().unwrap();
    // Per clone: its two sections and its thread's end (rmp #299), all
    // concurrent; on the outer thread, the spawning and the joining, both
    // serial (no clone runs until every clone has started, rmp #302; the
    // clones have ended), and its section from the clones' start until it
    // waits, concurrent (rmp #304).
    assert_eq!(
        (f.runs, f.sections, f.concurrent_sections),
        (2, 9, 7),
        "{f:?}"
    );
    let a = par.resources.alloc.as_ref().unwrap();
    // The helper threads of the clones' set-up and tear-down (4 × K
    // blocks) are measured code here.
    assert!(a.count >= 4 * K, "{a:?}");
    let all = b.run_data().points().task_stats();
    let r = lpg_bench::report::compute(lpg_bench::report::Kind::SumByName, None, &all);
    let text = lpg_bench::report::render(&r, b.run_data());
    let row = text
        .lines()
        .find(|l| l.starts_with("Par "))
        .unwrap_or_else(|| panic!("{text}"));
    assert!(row.contains("fwkConcurrent"), "{row}");
    assert!(
        text.contains("fwkConcurrent = a framework section inside the window"),
        "{text}"
    );
    // The outer sequence runs serially: its own sections are not
    // concurrent, but it holds the clones'.
    let outer = &stats_of(&b, "Outer")[0];
    let fo = outer.resources.framework.as_ref().unwrap();
    assert_eq!(fo.concurrent_sections, 7, "{fo:?}");
}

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
        resources: Default::default(),
        shared: false,
        needs_batching: false,
        outcome: Outcome::Ok,
        failed: 0,
        label: None,
    }
}

/// Two samples in one HdrHistogram bucket at 3 significant digits whose
/// highest equivalent value is above both.
const LO: u64 = 96_014_000;
const HI: u64 = 96_014_681;

/// rmp #292: a printed percentile is never above the exact maximum nor
/// below the exact minimum: for metric histogram deltas (also merged, and
/// the merged maximum is the largest run's exact value), latency
/// distributions, and the report's latency line.
#[test]
fn printed_percentiles_stay_within_the_exact_bounds() {
    let mut d = HistDelta::default();
    d.record(HI);
    d.record(LO);
    assert!(d.value_at_quantile(0.5) > HI, "the bucket top exceeds both");
    for q in [0.5, 0.9, 0.99, 1.0] {
        let v = d.quantile(q);
        assert!((LO..=HI).contains(&v), "q {q}: {v}");
    }
    assert_eq!((d.lo, d.hi, d.largest()), (LO, HI, HI));
    // Merged deltas: one run each; the merged maximum is exact.
    let mut a = HistDelta::default();
    a.record(LO);
    let mut b = HistDelta::default();
    b.record(HI);
    let mut m = HistDelta::default();
    m.merge(&a);
    m.merge(&b);
    assert_eq!((m.count, m.lo, m.hi, m.largest()), (2, LO, HI, HI));
    assert!(m.max() > HI, "the bucket top is not the maximum");
    assert!(m.quantile(0.99) <= HI && m.quantile(0.5) >= LO);
    // Through the spool's encoding (the report's rows read records back).
    let mut s = stat("T", 0, 1);
    s.resources.metrics.insert(
        "h".to_owned(),
        lpg_bench::probes::metrics::MetricDelta::Histogram(m.clone()),
    );
    let j = lpg_bench::results::stats_json(&s);
    let h = &j["resources"]["metrics"]["h"];
    assert_eq!(h["max"].as_u64(), Some(HI), "{h}");
    assert!(h["p99"].as_u64().unwrap() <= HI, "{h}");

    let mut l = Distribution::default();
    l.record(HI);
    l.record(LO);
    assert!(l.value_at_quantile(0.5) > HI);
    for q in [0.0, 0.5, 0.9, 0.999, 1.0] {
        let v = l.percentile(q);
        assert!((LO..=HI).contains(&v), "q {q}: {v}");
    }

    // The report's latency line.
    let b = run(P);
    {
        let mut points = b.run_data().points();
        for (i, v) in [HI, LO].into_iter().enumerate() {
            let p = points.mark_start();
            points.mark_end(p, stat("Lat", i as u64, v), None);
        }
    }
    let all = b.run_data().points().task_stats();
    let r = lpg_bench::report::compute(lpg_bench::report::Kind::SumByName, None, &all);
    let text = lpg_bench::report::render(&r, b.run_data());
    let line = text
        .lines()
        .find(|l| l.starts_with("  Lat service time"))
        .unwrap_or_else(|| panic!("{text}"));
    let field = |k: &str| -> f64 {
        line.split_whitespace()
            .find_map(|w| w.strip_prefix(&format!("{k}=")))
            .unwrap()
            .parse()
            .unwrap()
    };
    #[allow(clippy::cast_precision_loss)]
    let max_us = HI as f64 / 1e3;
    assert!((field("max") - max_us).abs() < 1e-3, "{line}");
    for k in ["p50", "p90", "p99", "p99.9"] {
        // Printed with one decimal: at most the maximum, rounded.
        assert!(field(k) <= (max_us * 10.0).round() / 10.0, "{line}");
    }
}

/// rmp #293: the write tasks hand lpg the copy of each statement's
/// parameters that `setup` made: every statement's parameters are moved,
/// none is cloned (a single writer has no concurrency abort to retry), so
/// no clone happens inside the window.
#[test]
fn write_tasks_move_parameters_copied_in_setup() {
    let work = Scratch::ram("e1-writes");
    let text = format!(
        "{}tx.size=10\nbatch.size=50\nsynthetic.edges=0\nsynthetic.nodes=200\nsource.forever=false\n\
         ResetSystemErase\nCreateDatabase\n{{ \"W\" AddNodes }} : 4\nResetInputs\n\
         {{ \"U\" UpdateProps(prop=w, key=id, type=int) }} : 4\nCloseDatabase\n",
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
    assert!(stats_of(&b, "AddNodes").iter().all(|s| s.records == 50));
    let (copied, moved, cloned, in_measured) = lpg_bench::tasks::ingest::parameter_uses();
    // 2 tasks × 4 runs × 5 transactions, at least one statement each.
    assert!(
        copied >= 40,
        "{copied} statements' parameters copied in setup"
    );
    assert_eq!(moved, copied, "parameters moved into lpg");
    assert_eq!((cloned, in_measured), (0, 0), "parameters cloned");
}

/// rmp #294: the run report's legend and `compare`'s header state that the
/// CPU figures include the framework's metrics sink, with no figure.
#[test]
fn cpu_legends_state_the_metrics_sink() {
    let s = lpg_bench::report::METRICS_SINK_CPU;
    assert!(
        s.contains("metrics sink") && s.contains("no figure is given"),
        "{s}"
    );
    assert!(
        !s.chars().any(|c| c == '%'),
        "a share would be an estimate: {s}"
    );
    let b = run(&format!("{P}Quick\n"));
    let all = b.run_data().points().task_stats();
    let r = lpg_bench::report::compute(lpg_bench::report::Kind::SumByName, None, &all);
    let text = lpg_bench::report::render(&r, b.run_data());
    assert!(text.contains(s), "{text}");
}
