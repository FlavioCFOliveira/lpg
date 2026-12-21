//! Sprint 12 batch G (rmp #301 to #303): a rate-paced wait is a framework
//! section, the start-up allocations of the framework's threads are the
//! framework's, and a one-thread parallel block's CPU outside its clone is
//! all in its framework sections.

use std::sync::{Arc, Barrier};

use lpg_bench::Benchmark;
use lpg_bench::stats::TaskStats;
use lpg_bench::task::Registry;

use crate::f1_cycle4::{block_own, cpu_us};
use crate::support::{self, stats_of};

const P: &str = "print.props=false\nlog.step=0\n";

/// rmp #301: in a rate-paced sequence of children that do nothing, the
/// CPU its window holds outside its children's windows (the previous
/// run's bookkeeping, the loop, entering and leaving the pacing sleep) is
/// the framework's, and its `fwkCPU` holds it: within 1 % (before: 14 %
/// short, rmp #300 FINDING R9).
#[test]
fn a_pacing_wait_is_a_framework_section() {
    const N: usize = 300;
    let mut b = Benchmark::from_text(
        &format!("{P}{{ \"R\" Wait(0s) }} : {N} : 3000/sec\n"),
        &[],
        &Registry::builtin(),
        support::opts(1),
    )
    .unwrap();
    b.execute().unwrap();
    let kids = stats_of(&b, "Wait(0s)");
    assert_eq!(kids.len(), N);
    let seq = &stats_of(&b, &format!("R_{N}_3000/sec"))[0];
    let between_us = cpu_us(seq) - kids.iter().map(cpu_us).sum::<i64>();
    let own_ns = seq.resources.framework.as_ref().unwrap().cpu_ns
        - kids
            .iter()
            .map(|k| k.resources.framework.as_ref().unwrap().cpu_ns)
            .sum::<u64>();
    #[allow(clippy::cast_precision_loss)]
    let (between, own) = (between_us as f64 * 1e3, own_ns as f64);
    eprintln!("between {between} ns, own fwkCPU {own} ns");
    assert!(between > 0.0, "{between}");
    assert!(
        (between - own).abs() <= 0.01 * between,
        "CPU between children {between} ns, own fwkCPU {own} ns"
    );
}

/// Every row named `name` and its measured allocations (count, bytes)
/// minus its direct children's: the rows one level down inside its window
/// on its thread or a descendant of it.
fn alloc_own(all: &[TaskStats], name: &str) -> Vec<(i128, i128)> {
    let al = |s: &TaskStats| {
        let a = s.resources.alloc.as_ref().unwrap();
        (i128::from(a.count), i128::from(a.bytes))
    };
    all.iter()
        .filter(|c| c.name == name)
        .map(|c| {
            let (mut n, mut b) = al(c);
            for k in all.iter().filter(|k| {
                k.depth == c.depth + 1
                    && (k.thread == c.thread || k.thread.starts_with(&format!("{}.", c.thread)))
                    && k.mono_start_ns >= c.mono_start_ns
                    && k.mono_end_ns <= c.mono_end_ns
            }) {
                let (kn, kb) = al(k);
                n -= kn;
                b -= kb;
            }
            (n, b)
        })
        .collect()
}

/// rmp #302: std's start-up of a thread allocates before the thread runs
/// any code of the framework (`thread_info::set_current_info`, a
/// process-wide `BTreeMap` that splits a node when the thread count
/// crosses its node size): for 1-, 2- and 4-thread parallel blocks of
/// children that do nothing and for a background task, the row's measured
/// allocations equal its children's (before: 2 allocations, 1 184 B, in
/// a block's row whenever the map split, rmp #300 FINDING R7). The map's
/// size is the number of live threads, so the runs are repeated with 0 to
/// 11 more idle threads, which makes the map split at a spawn in some of
/// them.
#[test]
fn thread_start_allocations_are_the_frameworks() {
    let text = format!(
        "{P}{{ \"MB\" {{ \"B\" Wait(0s) }} : * : 2000/sec & {{ \"F\" Wait(0.0002s) }} : 3 }}\n\
         {{ \"M1\" [ \"W1\" Wait(0s) ] }} : 3\n\
         {{ \"M2\" [ \"W2\" Wait(0s) ] : 2 }} : 3\n\
         {{ \"M4\" [ \"W4\" Wait(0s) ] : 4 }} : 3\n"
    );
    let mut bad = Vec::new();
    let mut rows = 0;
    for extra in 0..12 {
        let gate = Arc::new(Barrier::new(extra + 1));
        let idle: Vec<_> = (0..extra)
            .map(|_| {
                let g = Arc::clone(&gate);
                std::thread::spawn(move || {
                    g.wait();
                })
            })
            .collect();
        let mut b =
            Benchmark::from_text(&text, &[], &Registry::builtin(), support::opts(1)).unwrap();
        b.execute().unwrap();
        gate.wait();
        for h in idle {
            h.join().unwrap();
        }
        let all = b.run_data().points().task_stats();
        for name in ["W1_Par", "W2_2_Par", "W4_4_Par", "MB"] {
            let own = alloc_own(&all, name);
            assert!(!own.is_empty(), "no row {name}");
            rows += own.len();
            for o in own {
                if o != (0, 0) {
                    bad.push((extra, name, o));
                }
            }
        }
    }
    assert_eq!(rows, 12 * 10);
    assert!(
        bad.is_empty(),
        "(idle threads, row, measured allocations outside its children): {bad:?}"
    );
}

/// rmp #303: for one-thread parallel blocks of children that do nothing,
/// the block's CPU outside its clone's window is its own `fwkCPU` within
/// 2 % (before: 8 % short, rmp #300 FINDING R8: the clone's start-up
/// before its first reading, the spawning thread's CPU before it blocked,
/// and the exiting clone's tail after the joining section's last reading),
/// and so is its time.
#[test]
fn one_thread_block_cpu_is_all_framework_sections() {
    let mut b = Benchmark::from_text(
        &format!("{P}{{ \"S\" [ \"One\" Wait(0s) ] }} : 200\n"),
        &[],
        &Registry::builtin(),
        support::opts(1),
    )
    .unwrap();
    b.execute().unwrap();
    let (t, ft, c, fc) = block_own(&b, "One_Par");
    eprintln!("One_Par time {t} fwk {ft} cpu {c} fwkCPU {fc}");
    assert!(c > 0.0, "{c}");
    assert!((c - fc).abs() <= 0.02 * c, "CPU {c} ns, fwkCPU {fc} ns");
    assert!((t - ft).abs() <= 0.02 * t, "time {t} ns, fwk {ft} ns");
}
