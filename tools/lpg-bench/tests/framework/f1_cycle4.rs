//! Sprint 12 batch F (rmp #296 to #298): the framework sections hold the
//! framework's CPU between a serial sequence's children, the
//! `GraphDigest` window holds no registration of its export location, and
//! the authoriser allocates nothing inside lpg's windows.

use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use lpg::auth::{Action, Authoriser, Object};
use lpg_bench::Benchmark;
use lpg_bench::probes::{Probes, SectionClock, alloc};
use lpg_bench::task::Registry;

use crate::support::{self, Scratch, stats_of};

const P: &str = "print.props=false\nlog.step=0\n";

pub(crate) fn cpu_us(s: &lpg_bench::stats::TaskStats) -> i64 {
    let c = s.resources.cpu.as_ref().unwrap();
    c.user_us + c.sys_us
}

/// rmp #296: at a window edge of a process-clock section, the section
/// clock's reading is the window's own `getrusage` reading, so the section
/// clocks at the two ends of a window differ by exactly the window's
/// `user + sys`.
#[test]
fn a_process_section_ends_at_the_windows_own_cpu_reading() {
    let probes = Probes::new(
        Err("off in this test".to_owned()),
        Err("off in this test".to_owned()),
        None,
        false,
    );
    for _ in 0..50 {
        let s = probes.start_with(SectionClock::Process);
        let c0 = s.section_cpu;
        let mut x = 0u64;
        for i in 0..std::hint::black_box(20_000u64) {
            x = std::hint::black_box(x.wrapping_mul(31).wrapping_add(i));
        }
        let e = probes.end_with(s, || {}, false);
        let c = e.resources.cpu.as_ref().unwrap();
        let window_ns = u64::try_from(c.user_us + c.sys_us).unwrap() * 1_000;
        assert_eq!(e.section_cpu - c0, window_ns, "{c:?}");
    }
}

/// rmp #296: in a serial sequence of children that do nothing, the CPU
/// the sequence's window holds outside its children's windows is the
/// framework's, and its `fwkCPU` holds it: within 1 % (before: 7.9 %
/// short, rmp #295 FINDING R4). What is left is the sequence's own two
/// edges (its window's start to its first child's section, and its
/// release section's end to its window's end).
#[test]
fn framework_cpu_holds_the_cpu_between_serial_children() {
    const N: usize = 500;
    let mut b = Benchmark::from_text(
        &format!("{P}{{ \"W\" Wait(0s) }} : {N}\n"),
        &[],
        &Registry::builtin(),
        support::opts(1),
    )
    .unwrap();
    b.execute().unwrap();
    let kids = stats_of(&b, "Wait(0s)");
    assert_eq!(kids.len(), N);
    let seq = &stats_of(&b, &format!("W_{N}"))[0];
    let between_us = cpu_us(seq) - kids.iter().map(cpu_us).sum::<i64>();
    let own_ns = seq.resources.framework.as_ref().unwrap().cpu_ns
        - kids
            .iter()
            .map(|k| k.resources.framework.as_ref().unwrap().cpu_ns)
            .sum::<u64>();
    #[allow(clippy::cast_precision_loss)]
    let (between, own) = (between_us as f64 * 1e3, own_ns as f64);
    assert!(between > 0.0, "{between}");
    assert!(
        (between - own).abs() <= 0.01 * between,
        "CPU between children {between} ns, own fwkCPU {own} ns"
    );
}

/// rmp #297: the `GraphDigest` window holds lpg's export alone: the
/// discarding location is registered in `setup`, and no thread count is
/// asked for, so the window reads no cgroup file. Its reads are lpg's own
/// and the probes' (before: 10 more per digest, `available_parallelism`),
/// and the digest check of the round passes.
///
/// lpg's reads, `syscr` less the probes' counted reads (rmp #339
/// FINDING): the first read of the one data-file page that the export is
/// the first to touch (window 1 only), and glibc's one read of
/// `/proc/sys/vm/overcommit_memory`, done once per process at the first
/// heap trim of a thread arena (`check_may_shrink_heap`), which falls in
/// whichever window an lpg thread first trims. So at most 2 over the two
/// windows; a registration would add 10 to each. The probes' reads are
/// not a constant: the end edge names each thread that lpg started in
/// the window (`/proc/self/task/*/comm`, two reads each).
#[test]
fn the_digest_window_holds_no_registration() {
    let work = Scratch::ram("f1-digest");
    let text = format!(
        "{P}graph.source=synthetic\nsynthetic.nodes=400\nsynthetic.edges=0\n\
         synthetic.types=1\nsynthetic.skew=0\nbatch.size=100\nsource.forever=true\n\
         memory.cap=64M\ntx.size=10\nResetSystemErase\nCreateDatabase\n{{ AddNodes }} : 4\n\
         GraphDigest\n{{ AddNodes }} : 2\nGraphDigest\nCloseDatabase\n"
    );
    let mut b = Benchmark::from_text(
        &text,
        &[],
        &Registry::builtin(),
        support::opts_in(1, work.path()),
    )
    .unwrap();
    b.execute().unwrap();
    let rows = stats_of(&b, "GraphDigest");
    assert_eq!(rows.len(), 2);
    let mut lpg_reads = 0;
    for r in &rows {
        assert_eq!(r.outcome, lpg_bench::stats::Outcome::Ok, "{r:?}");
        let io = r.resources.io.as_ref().unwrap();
        assert!(io.probe_reads >= 1 && io.syscr >= io.probe_reads, "{io:?}");
        lpg_reads += io.syscr - io.probe_reads;
    }
    let io: Vec<_> = rows.iter().map(|r| r.resources.io.as_ref()).collect();
    assert!(lpg_reads <= 2, "lpg's reads {lpg_reads}: {io:?}");
}

/// rmp #298: 1 000 authorisations allocate nothing (before: one 1-byte
/// block each), and each answer is `true` at its first poll.
#[test]
fn the_authoriser_allocates_nothing() {
    let a = lpg_bench::tasks::AllowAll;
    let object = Object::Transaction(7);
    let mut cx = Context::from_waker(Waker::noop());
    // Warm the probes so that the window holds only the calls below.
    drop(alloc::end(alloc::start()));
    let s = alloc::start();
    for _ in 0..1_000 {
        let f = a.authorise("lpg-bench", Action::Read, &object, "lpg-bench");
        let mut f = pin!(f);
        assert_eq!(f.as_mut().poll(&mut cx), Poll::Ready(true));
    }
    let d = alloc::end(s).unwrap();
    assert_eq!(
        (d.count, d.bytes, d.framework_count, d.framework_bytes),
        (0, 0, 0, 0),
        "{d:?}"
    );
}

/// Per parallel block row named `name`: (block elapsed − clones' elapsed,
/// own `fwk` elapsed, block CPU − clones' CPU, own `fwkCPU`), summed over
/// the rows, ns; the clones are the rows one level down inside the
/// block's window on its clone threads.
pub(crate) fn block_own(b: &Benchmark, name: &str) -> (f64, f64, f64, f64) {
    let all = b.run_data().points().task_stats();
    let (mut t, mut ft, mut c, mut fc) = (0.0, 0.0, 0.0, 0.0);
    for blk in all.iter().filter(|s| s.name == name) {
        let kids: Vec<_> = all
            .iter()
            .filter(|k| {
                k.depth == blk.depth + 1
                    && k.thread.starts_with(&format!("{}.", blk.thread))
                    && k.mono_start_ns >= blk.mono_start_ns
                    && k.mono_end_ns <= blk.mono_end_ns
            })
            .collect();
        assert!(!kids.is_empty(), "{name}");
        let fw = |s: &lpg_bench::stats::TaskStats| *s.resources.framework.as_ref().unwrap();
        #[allow(clippy::cast_precision_loss)]
        {
            t += (blk.elapsed_ns - kids.iter().map(|k| k.elapsed_ns).sum::<u64>()) as f64;
            ft += (fw(blk).elapsed_ns - kids.iter().map(|k| fw(k).elapsed_ns).sum::<u64>()) as f64;
            c += (cpu_us(blk) - kids.iter().map(|k| cpu_us(k)).sum::<i64>()) as f64 * 1e3;
            fc += (fw(blk).cpu_ns - kids.iter().map(|k| fw(k).cpu_ns).sum::<u64>()) as f64;
        }
    }
    (t, ft, c, fc)
}

/// rmp #299: creating and joining a parallel block's threads is framework
/// work: for one-thread blocks of children that do nothing, the block's
/// time and CPU outside its clone's window are within 10 % of its own
/// `fwk` and `fwkCPU` (before: about 60 %, rmp #296 FINDING 2650), and no
/// section of a one-thread block started where no measured code runs
/// elsewhere is labelled concurrent (each is a serial section since rmp
/// #303, which starts the clone's first section on the spawning thread;
/// under #299 the spawning was a concurrent section); for four-thread
/// blocks, the
/// block's CPU outside its clones' windows is within 10 % of its own
/// `fwkCPU`.
#[test]
fn parallel_block_threads_are_framework_work() {
    let mut b = Benchmark::from_text(
        &format!(
            "{P}{{ \"S\" [ \"One\" Wait(0s) ] }} : 40\n{{ \"T\" [ \"Four\" Wait(0s) ] : 4 }} : 20\n"
        ),
        &[],
        &Registry::builtin(),
        support::opts(1),
    )
    .unwrap();
    b.execute().unwrap();
    let (t, ft, c, fc) = block_own(&b, "One_Par");
    eprintln!("One_Par time {t} fwk {ft} cpu {c} fwkCPU {fc}");
    assert!((t - ft).abs() <= 0.1 * t, "time {t} ns, fwk {ft} ns");
    assert!((c - fc).abs() <= 0.1 * c, "CPU {c} ns, fwkCPU {fc} ns");
    let one = &stats_of(&b, "One_Par")[0];
    assert_eq!(
        one.resources
            .framework
            .as_ref()
            .unwrap()
            .concurrent_sections,
        0
    );
    let (t4, ft4, c4, fc4) = block_own(&b, "Four_4_Par");
    eprintln!("Four_4_Par time {t4} fwk {ft4} cpu {c4} fwkCPU {fc4}");
    assert!((c4 - fc4).abs() <= 0.1 * c4, "CPU {c4} ns, fwkCPU {fc4} ns");
}
