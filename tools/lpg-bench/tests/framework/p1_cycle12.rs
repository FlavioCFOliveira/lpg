//! Batch P (rmp #340): the process CPU the framework reads at a window's
//! edge holds the CPU of every other thread that is running at that edge,
//! not only up to that thread's last scheduler tick or context switch.

use std::sync::Barrier;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use lpg_bench::probes::{Probes, SectionClock, mono_ns, thread_cpu_ns, thread_cpu_ns_of};

fn probes() -> Probes {
    Probes::new(
        Err("off in this test".to_owned()),
        Err("off in this test".to_owned()),
        None,
        false,
    )
}

fn gettid() -> i32 {
    rustix::thread::gettid().as_raw_nonzero().get()
}

/// Windows read; two edges each.
const WINDOWS: usize = 150;

/// rmp #340: a thread spins on another CPU through 150 framework windows
/// (300 edges), every other window with the off-CPU readings (whose
/// start edge reads the other threads' clocks itself). At each edge the
/// window's process CPU reading is compared with the threads' own clocks
/// read right after it: the spinning thread's, read from this thread,
/// plus this thread's, plus the CPU of the process's other threads,
/// measured while the spinner is blocked (libtest's main thread, blocked,
/// and any thread that has ended). The reference runs ahead of the
/// reading by the CPU both threads ran between the reading and the
/// reference reads, at most twice the elapsed time from the window's
/// clock at that edge (read next to the reading) to the reference reads.
/// The test asserts the mean of what the reading falls short of the
/// reference beyond that allowance. Before rmp #340 the reading held the
/// spinner's CPU only up to its last tick or clock read (Linux
/// `kernel/sched/cputime.c` `thread_group_cputime`), here this thread's
/// previous reference read: a mean shortfall of 98-103 µs over five runs
/// (end edges 198 µs median, about the window's length); after it 0.9-1.6
/// µs.
#[test]
fn a_window_edge_reads_the_cpu_of_a_thread_running_through_it() {
    let probes = probes();
    let stop = AtomicBool::new(false);
    let spinner = AtomicI32::new(0);
    // The spinner blocks here before it spins and after it stops, so that
    // the other threads' CPU is measured while it is blocked.
    let steps = Barrier::new(2);
    let (short, edges) = std::thread::scope(|sc| {
        sc.spawn(|| {
            spinner.store(gettid(), Ordering::Release);
            steps.wait();
            steps.wait();
            let mut x = 0u64;
            while !stop.load(Ordering::Relaxed) {
                x = std::hint::black_box(x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1));
            }
            steps.wait();
            steps.wait();
        });
        steps.wait();
        let sp = spinner.load(Ordering::Acquire);
        // The CPU of the process's other threads, blocked (libtest's main
        // thread) or ended: the process clock less the spinner's clock
        // (blocked) and this thread's (read right after).
        let others = || {
            let p = lpg_bench::probes::process_cpu_ns();
            let o = thread_cpu_ns();
            let s = thread_cpu_ns_of(sp).expect("the spinner is alive");
            p.saturating_sub(s).saturating_sub(o)
        };
        // The spinner reaches its second wait meanwhile.
        std::thread::sleep(std::time::Duration::from_millis(1));
        let base = others();
        steps.wait();
        // (shortfall beyond the allowance, ns) per edge.
        let mut short = Vec::with_capacity(2 * WINDOWS);
        let reference = |at: u64, reading: u64, short: &mut Vec<i64>| {
            let r = thread_cpu_ns_of(sp).expect("the spinner is alive") + thread_cpu_ns() + base;
            let m = mono_ns();
            let allowance = 2 * m.saturating_sub(at);
            #[allow(clippy::cast_possible_wrap)]
            short.push(r as i64 - allowance as i64 - reading as i64);
        };
        for i in 0..WINDOWS {
            let s = probes.start_marked(SectionClock::Process, None, i % 2 == 1);
            reference(s.t0, s.section_cpu, &mut short);
            let t = mono_ns();
            while mono_ns() < t + 200_000 {
                std::hint::spin_loop();
            }
            let e = probes.end(s);
            reference(e.t1, e.section_cpu, &mut short);
        }
        stop.store(true, Ordering::Relaxed);
        steps.wait();
        std::thread::sleep(std::time::Duration::from_millis(1));
        let after = others();
        steps.wait();
        assert!(after.abs_diff(base) < 5_000, "{base} {after}");
        (short, 2 * WINDOWS)
    });
    #[allow(clippy::cast_precision_loss)]
    let mean = short.iter().map(|&x| x.max(0) as f64).sum::<f64>() / edges as f64;
    let mut sorted = short.clone();
    sorted.sort_unstable();
    eprintln!(
        "edges {edges} mean shortfall {mean:.0} ns, median {} max {} min {}",
        sorted[edges / 2],
        sorted[edges - 1],
        sorted[0]
    );
    assert!(edges >= 200);
    assert!(mean <= 50_000.0, "mean shortfall {mean:.0} ns: {sorted:?}");
}
