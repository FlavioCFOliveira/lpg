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

fn cpu_us(s: &lpg_bench::stats::TaskStats) -> i64 {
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
/// and the probe's `/proc/self/io` read (before: 10 more per digest,
/// `available_parallelism`), and the digest check of the round passes.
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
    for r in &rows {
        assert_eq!(r.outcome, lpg_bench::stats::Outcome::Ok, "{r:?}");
        let io = r.resources.io.as_ref().unwrap();
        assert!(io.syscr <= 2, "{io:?}");
    }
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
