//! rmp #114: the executor's record and run counts follow Lucene's code
//! (sequence = sum of its children, control tasks 0; DECISION 1583), the
//! ported cases of Lucene's `TestPerfTasksLogic` (@ `3d903e3`,
//! Apache-2.0) with counting tasks, rate pacing, properties by round and
//! determinism.

use crate::support::{self, TEN_ITEMS, run, stats_of};

const P: &str = "print.props=false\nlog.step=0\n";

#[test]
fn serial_repetition_counts() {
    let (b, log, n) = run(&format!("{P}{{ Count }} : 30\n"), 1);
    assert_eq!(n, 30);
    assert_eq!(log.calls("Count"), 30);
    let c = stats_of(&b, "Count");
    assert_eq!(c.len(), 30);
    assert!(c.iter().all(|s| s.records == 1 && s.num_runs == 1));
    let s = stats_of(&b, "Seq_30");
    assert_eq!(s.len(), 1);
    assert_eq!(
        s[0].records, 30,
        "a sequence counts the sum of its children"
    );
}

#[test]
fn parallel_repetition_counts() {
    let (b, log, n) = run(&format!("{P}[ Count ] : 4\n"), 1);
    assert_eq!(n, 4);
    assert_eq!(log.calls("Count"), 4);
    let c = stats_of(&b, "Count");
    assert_eq!(c.len(), 4);
    let mut threads: Vec<String> = c.iter().map(|s| s.thread.clone()).collect();
    threads.sort();
    threads.dedup();
    assert_eq!(threads.len(), 4, "one clone per thread: {threads:?}");
    assert!(
        c.iter().all(|s| s.shared),
        "clones of a multi-thread sequence are shared"
    );
    assert_eq!(stats_of(&b, "Par_4")[0].records, 4);
}

#[test]
fn no_child_stats_counts() {
    let (b, log, n) = run(&format!("{P}{{ Count > : 100\n"), 1);
    assert_eq!(n, 100);
    assert_eq!(log.calls("Count"), 100);
    assert!(
        stats_of(&b, "Count").is_empty(),
        "`>` records no child statistics"
    );
    let s = stats_of(&b, "Seq_100");
    assert_eq!((s.len(), s[0].records), (1, 100));
}

#[test]
fn disabled_count_records_zero_but_runs() {
    let (b, log, n) = run(&format!("{P}{{ \"R\" -Count CountB }}\n"), 1);
    assert_eq!(n, 2);
    assert_eq!(log.calls("Count"), 1);
    let c = stats_of(&b, "Count");
    assert_eq!((c[0].records, c[0].num_runs), (0, 1));
    assert_eq!(stats_of(&b, "R")[0].records, 2);
}

#[test]
fn fixed_time_sequence() {
    let (b, log, n) = run(&format!("{P}{{ Count }} : 2s\n"), 1);
    let s = stats_of(&b, "Seq");
    assert_eq!(s.len(), 1);
    assert!(n > 0 && n == log.calls("Count"), "n {n}");
    assert!(
        s[0].elapsed_ns >= 2_000_000_000,
        "elapsed {}",
        s[0].elapsed_ns
    );
    // It stops after the first full pass past the time (one Count is µs).
    assert!(
        s[0].elapsed_ns < 2_100_000_000,
        "elapsed {}",
        s[0].elapsed_ns
    );
    let last = log.starts.lock().unwrap().last().unwrap().1;
    let first = log.starts.lock().unwrap()[0].1;
    assert!(last - first >= 2_000_000_000 - 10_000_000);
}

#[test]
fn exhaust_over_a_ten_item_source() {
    let (b, log, n) = run(&format!("{TEN_ITEMS}{{ Pull }} : *\n"), 1);
    assert_eq!(n, 10);
    assert_eq!(log.calls("Pull"), 11, "the 11th call meets the end");
    let p = stats_of(&b, "Pull");
    assert_eq!(p.len(), 10, "the exhausted call keeps no figure (Lucene)");
    assert_eq!(stats_of(&b, "Seq_Exhaust")[0].records, 10);
}

#[test]
fn rate_paced_sequence_never_starts_early() {
    let t_before = lpg_bench::probes::mono_ns();
    let log = std::sync::Arc::new(support::Log::default());
    let reg = support::registry(&log);
    let mut b = lpg_bench::Benchmark::from_text(
        &format!("{P}{{ Count }} : 20 : 10/sec\n"),
        &[],
        &reg,
        support::opts(1),
    )
    .unwrap();
    let t0 = lpg_bench::probes::mono_ns();
    assert!(t0 >= t_before);
    let n = b.execute().unwrap();
    assert_eq!(n, 20);
    let starts = log.starts.lock().unwrap().clone();
    assert_eq!(starts.len(), 20);
    for (i, (_, s, _)) in starts.iter().enumerate() {
        let scheduled_floor = t0 + i as u64 * 100_000_000;
        assert!(
            *s >= scheduled_floor,
            "run {i} started {} ns early",
            scheduled_floor - s
        );
    }
    let seq = stats_of(&b, "Seq_20_10/sec");
    assert_eq!(seq[0].records, 20);
    assert!(seq[0].elapsed_ns >= 1_900_000_000);
    // Each child records its response time from its scheduled start.
    let points = b.run_data().points();
    let l = points.latency("Count").unwrap();
    assert_eq!((l.service.len(), l.response.len()), (20, 20));
    assert!(l.response.max() >= l.service.min());
}

/// Lucene `testIndexAndSearchTasks`: 200 + 70 + 9 searches.
#[test]
fn lucene_index_and_search_counts() {
    let (_, log, _) = run(
        &format!("{P}{{ Count }} : 200\n[ Count > : 70\n[ Count > : 9\n"),
        1,
    );
    assert_eq!(log.calls("Count"), 279);
}

/// Lucene `testExhaustContentSource`: a one-element source, then 139
/// searches.
#[test]
fn lucene_exhaust_content_source() {
    let text = TEN_ITEMS.replace("synthetic.nodes=10", "synthetic.nodes=1")
        + "{ Pull } : *\n{ Count } : 100\n[ Count > : 30\n[ Count > : 9\n";
    let (b, log, _) = run(&text, 1);
    assert_eq!(stats_of(&b, "Seq_Exhaust")[0].records, 1);
    assert_eq!(log.calls("Count"), 139);
}

/// Lucene `testDisableCounting`: `Rounds` counts `20 + 2n`.
#[test]
fn lucene_disable_counting() {
    for disable in [true, false] {
        let d = if disable { "-" } else { "" };
        let n = u64::from(!disable);
        let text = TEN_ITEMS.replace("synthetic.nodes=10", "synthetic.nodes=20")
            + &format!(
                "{{ \"Rounds\"\n  ResetInputs\n  {d}Count\n  {{ \"AddDocs\" Pull > : *\n  {d}  CountA\n}}\nRepSumByName\n"
            );
        let (b, _, _) = run(&text, 1);
        assert_eq!(
            stats_of(&b, "Rounds")[0].records,
            20 + 2 * n,
            "disable {disable}"
        );
        assert_eq!(stats_of(&b, "Count")[0].records, n);
        assert_eq!(stats_of(&b, "CountA")[0].records, n);
    }
}

/// Lucene `testParallelExhausted` (LUCENE-941): `{ [ AddDoc ] : 4 } : *`
/// twice around `ResetInputs` reads the 20 elements twice.
#[test]
fn lucene_parallel_exhausted() {
    let text = TEN_ITEMS.replace("synthetic.nodes=10", "synthetic.nodes=20")
        + "{ [ Pull ] : 4 } : *\nResetInputs\n{ [ Pull ] : 4 } : *\n";
    let (_, _, n) = run(&text, 1);
    assert_eq!(n, 40);
}

/// Lucene `testExhaustedLooped` (LUCENE-1115): exhaustion inside a loop
/// ends the inner sequence each round.
#[test]
fn lucene_exhausted_looped() {
    let text = TEN_ITEMS.replace("synthetic.nodes=10", "synthetic.nodes=20")
        + "{ \"Rounds\"\n  ResetInputs\n  { \"AddDocs\" Pull > : *\n} : 2\n";
    let (b, _, n) = run(&text, 1);
    assert_eq!(n, 40);
    let a = stats_of(&b, "AddDocs_Exhaust");
    assert_eq!(
        a.iter().map(|s| s.records).collect::<Vec<_>>(),
        vec![20, 20]
    );
}

/// Lucene `testDocMakerThreadSafety`: 4 threads × 250 from a forever source.
#[test]
fn lucene_doc_maker_thread_safety() {
    let text = TEN_ITEMS.replace("source.forever=false", "source.forever=true")
        + "[ { Pull > : 250 ] : 4\n";
    let (_, log, n) = run(&text, 1);
    assert_eq!((n, log.calls("Pull")), (1000, 1000));
}

/// Lucene `testParallelDocMaker`: 4 threads exhaust one source together,
/// each element read once.
#[test]
fn lucene_parallel_doc_maker() {
    let text =
        TEN_ITEMS.replace("synthetic.nodes=10", "synthetic.nodes=20") + "[ { Pull } : * ] : 4\n";
    let (_, _, n) = run(&text, 1);
    assert_eq!(n, 20);
}

/// Lucene `testBGSearchTaskThreads`: a background parallel sequence that
/// never exhausts stops at the end of its sequence.
#[test]
fn lucene_background_threads_stop() {
    let text = format!(
        "{P}{{\n  [ \"XSearch\" {{ Count > : * ] : 2 &-1\n  Wait(0.5)\n}}\nRepSumByPref X\n"
    );
    let (b, log, _) = run(&text, 1);
    let w = stats_of(&b, "Wait(0.5)");
    let names: Vec<String> = b
        .run_data()
        .points()
        .archive()
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert_eq!(w.len(), 1, "{names:?}");
    assert!(w[0].elapsed_ns >= 500_000_000);
    let x = stats_of(&b, "XSearch_2_Par");
    assert_eq!(x.len(), 1, "the background sequence ended and was recorded");
    assert_eq!(
        x[0].records,
        log.calls("Count"),
        "background records add to their sequence"
    );
    let reports: Vec<_> = b
        .run_data()
        .reports()
        .into_iter()
        .filter(|r| r["type"] == "report")
        .collect();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0]["task"], "RepSumByPref");
    assert_eq!(reports[0]["rows"][0]["name"], "XSearch_2_Par");
}

#[test]
fn control_tasks_count_zero() {
    let text =
        format!("{P}{{ \"R\" NewRound ClearStats ResetInputs SetProp(x, z) Wait(0.01) Prop }}\n");
    let (b, log, n) = run(&text, 1);
    assert_eq!(n, 1, "only Prop counts");
    // `R` started before ClearStats: it is in the archive only.
    let r: Vec<_> = b
        .run_data()
        .points()
        .archive()
        .into_iter()
        .filter(|s| s.name == "R")
        .collect();
    assert_eq!(r[0].records, 1);
    assert!(stats_of(&b, "R").is_empty());
    assert_eq!(log.values(), vec![("x".to_owned(), "z".to_owned())]);
    assert_eq!(b.run_data().config().round(), 1);
    let w = stats_of(&b, "Wait(0.01)");
    assert_eq!((w.len(), w[0].records), (1, 0));
    assert!(stats_of(&b, "SetProp(x, z)")[0].records == 0);
    assert!(
        stats_of(&b, "NewRound").is_empty(),
        "NewRound records no statistics"
    );
}

#[test]
fn clear_stats_keeps_the_archive() {
    let (b, _, _) = run(&format!("{P}Count\nCount\nClearStats\nCountA\n"), 1);
    let names: Vec<String> = b
        .run_data()
        .points()
        .task_stats()
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert_eq!(names, vec!["CountA"]);
    // The root sequence started before ClearStats: archive only (Lucene
    // drops it from its points).
    assert_eq!(b.run_data().points().archive().len(), 4);
}

#[test]
fn setprop_on_a_by_round_property_is_fatal() {
    let log = std::sync::Arc::new(support::Log::default());
    let reg = support::registry(&log);
    let mut b = lpg_bench::Benchmark::from_text(
        &format!("{P}x=col:a:b\nSetProp(x, c)\n"),
        &[],
        &reg,
        support::opts(1),
    )
    .unwrap();
    let e = b.execute().unwrap_err().to_string();
    assert!(e.contains("cannot modify the by-round property x"), "{e}");
}

#[test]
fn property_by_round_cycles_and_is_a_report_column() {
    let text = "print.props=false\nlog.step=0\nx=col:a:b:c\n{ Prop NewRound } : 4\n";
    let (b, log, _) = run(text, 1);
    let vals: Vec<String> = log.values().into_iter().map(|(_, v)| v).collect();
    assert_eq!(vals, vec!["a", "b", "c", "a"]);
    let stats = b.run_data().points().task_stats();
    let r = lpg_bench::report::compute(lpg_bench::report::Kind::SumByNameRound, None, &stats);
    let text = lpg_bench::report::render(&r, b.run_data());
    let header = text.lines().find(|l| l.starts_with("Operation")).unwrap();
    let cols: Vec<&str> = header.split_whitespace().collect();
    assert_eq!(&cols[..3], &["Operation", "round", "col"], "{header}");
    let prop_rows: Vec<Vec<&str>> = text
        .lines()
        .filter(|l| l.starts_with("Prop"))
        .map(|l| {
            l.split(|c: char| c.is_whitespace() || c == '-')
                .filter(|s| !s.is_empty())
                .collect()
        })
        .collect();
    let by_round: Vec<(&str, &str)> = prop_rows.iter().map(|r| (r[1], r[2])).collect();
    assert_eq!(
        by_round,
        vec![("0", "a"), ("1", "b"), ("2", "c"), ("3", "a")],
        "{text}"
    );
    // `--set` overrides a by-round property.
    let reg = support::registry(&log);
    let b = lpg_bench::Benchmark::from_text(
        text_with_header(),
        &[("x".to_owned(), "plain".to_owned())],
        &reg,
        support::opts(1),
    )
    .unwrap();
    assert_eq!(b.run_data().config().get_str("x"), Some("plain"));
    assert!(!b.run_data().config().is_by_round("x"));
}

fn text_with_header() -> &'static str {
    "print.props=false\nx=col:a:b:c\nProp\n"
}

#[test]
fn same_file_and_seed_give_the_same_order_and_draws() {
    let text = format!("{P}{{ Draw [ Draw ] : 3 {{ Draw CountA }} : 2 [ {{ Draw }} : 2 ] : 2 }}\n");
    let snapshot = |seed: u64| {
        let (b, log, _) = run(&text, seed);
        let mut draws = log.values();
        draws.sort();
        let order: Vec<(String, String)> = b
            .run_data()
            .points()
            .task_stats()
            .into_iter()
            .filter(|s| s.thread == "0")
            .map(|s| (s.name, s.thread))
            .collect();
        (draws, order)
    };
    let a = snapshot(0xfeed);
    let b = snapshot(0xfeed);
    assert_eq!(a, b);
    assert_eq!(a.0.len(), 1 + 3 + 2 + 4);
    let c = snapshot(0xbeef);
    assert_ne!(a.0, c.0, "another seed draws other values");
}

/// rmp #124 FINDING (long-run step 2): the framework's heap grew by about
/// 11.8 KB per task run (3.67 GB for the 312 350 runs of
/// `ldbc-snb/interactive-mix.alg`), every run's statistics kept twice in
/// memory. The records now go to the spool: over 20 000 more repetitions
/// (40 000 runs: the sequence and its task) the live heap grows by the
/// spool index (16 B per run, doubled at most by the vector's growth) and
/// the spool's write buffer (below 1 MiB), not by the records. Before the
/// spool it grew by 1 462.6 B per run of this no-op task (this test on
/// the code before the fix).
#[test]
fn memory_stays_flat_over_many_task_runs() {
    use lpg_bench::task::{PerfTask, TaskCtx, TaskError};
    use std::sync::{Arc, Mutex};
    // Raw tasks: the logging test tasks keep a log entry per call.
    #[derive(Clone)]
    struct Nop;
    impl PerfTask for Nop {
        fn do_logic(&mut self, _: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
            Ok(1)
        }
        fn clone_task(&self) -> Box<dyn PerfTask> {
            Box::new(Nop)
        }
    }
    #[derive(Clone)]
    struct Live(Arc<Mutex<Vec<u64>>>);
    impl PerfTask for Live {
        fn do_logic(&mut self, _: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
            let mut v = self.0.lock().unwrap();
            v.reserve(1);
            v.push(lpg_bench::ALLOCATOR.snapshot().current_bytes);
            Ok(1)
        }
        fn clone_task(&self) -> Box<dyn PerfTask> {
            Box::new(self.clone())
        }
    }
    let marks = Arc::new(Mutex::new(Vec::with_capacity(4)));
    let mut reg = lpg_bench::task::Registry::builtin();
    reg.register("Nop", |_| Ok(Box::new(Nop) as Box<dyn PerfTask>));
    let m2 = Arc::clone(&marks);
    reg.register("Live", move |_| {
        Ok(Box::new(Live(Arc::clone(&m2))) as Box<dyn PerfTask>)
    });
    const REPS: u64 = 20_000;
    let text = format!("{P}{{ \"Warm\" Nop }} : 2000\nLive\n{{ \"Many\" Nop }} : {REPS}\nLive\n");
    let mut b = lpg_bench::Benchmark::from_text(&text, &[], &reg, support::opts(1)).expect("build");
    b.execute().expect("run");
    let m = marks.lock().unwrap().clone();
    assert_eq!(m.len(), 2);
    let runs = 2 * REPS;
    #[allow(clippy::cast_precision_loss)]
    let per_run = (m[1] as f64 - m[0] as f64) / runs as f64;
    println!("live heap {} -> {} B: {per_run:.1} B per run", m[0], m[1]);
    // 16 B of index, up to 32 B while the vector doubles, and the write
    // buffer's < 1 MiB spread over the runs (26 B per run here).
    assert!(
        per_run < 64.0,
        "the heap grew by {per_run:.1} B per task run ({} -> {} B)",
        m[0],
        m[1]
    );
    assert_eq!(
        stats_of(&b, "Nop").len() as u64,
        2000 + REPS,
        "every run is recorded"
    );
}

/// rmp #129 FINDING: a label a task sets in its unmeasured `setup` (as
/// `SnbOp` and `SnbUpdate` do when they choose their operation) is the
/// run's label; the executor erased it after `setup`, so the runs of
/// several operations shared one key and one median. `SetupLabel`
/// labels each run `L: op <i>` in `setup`, cycling over three operations.
#[test]
fn a_label_set_in_setup_labels_the_run() {
    use lpg_bench::task::{PerfTask, TaskCtx, TaskError};
    #[derive(Clone, Default)]
    struct SetupLabel(u64);
    impl PerfTask for SetupLabel {
        fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
            ctx.set_label("L", &format!("op {}", self.0 % 3));
            self.0 += 1;
            Ok(())
        }
        fn do_logic(&mut self, _: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
            Ok(1)
        }
        fn clone_task(&self) -> Box<dyn PerfTask> {
            Box::new(self.clone())
        }
    }
    let mut reg = lpg_bench::task::Registry::builtin();
    reg.register("SetupLabel", |_| {
        Ok(Box::new(SetupLabel::default()) as Box<dyn PerfTask>)
    });
    let text = format!("{P}{{ \"S\" SetupLabel }} : 6\n");
    let mut b = lpg_bench::Benchmark::from_text(&text, &[], &reg, support::opts(1)).expect("build");
    b.execute().expect("run");
    let labels: Vec<String> = stats_of(&b, "SetupLabel")
        .iter()
        .map(|s| {
            s.label.as_ref().map_or_else(
                || "none".to_owned(),
                |l| format!("{}: {}", l.category, l.task),
            )
        })
        .collect();
    assert_eq!(
        labels,
        [
            "L: op 0", "L: op 1", "L: op 2", "L: op 0", "L: op 1", "L: op 2"
        ]
    );
}
