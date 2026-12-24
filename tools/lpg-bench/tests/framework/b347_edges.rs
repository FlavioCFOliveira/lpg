//! rmp #347, #348: what the other threads alive add to a window, in its
//! process CPU and in its hardware counters.

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use lpg_bench::probes::hw::HwCounters;
use lpg_bench::probes::{
    Measure, Probes, SectionClock, mono_ns, own_tid, thread_cpu_ns, thread_cpu_ns_of,
};

use crate::support::{self, Scratch};

fn probes(hw: Measure<HwCounters>) -> Probes {
    Probes::new(hw, Err("off in this test".to_owned()), None, false)
}

/// rmp #347: the end edge reads the threads it knows before it looks for
/// new ones. A thread that starts inside the window and still runs at its
/// end is read all the same: the window's CPU falls short of the two
/// threads' own clocks, read right after it, by no more than what they ran
/// since. Without that read the kernel gives its CPU up to its last
/// scheduler tick, up to 1 ms less (rmp #339 FINDING 3005).
#[test]
fn a_thread_started_inside_a_window_is_read_at_its_end() {
    const WINDOWS: usize = 40;
    let probes = probes(Err("off in this test".to_owned()));
    let mut short = Vec::with_capacity(WINDOWS);
    for i in 0..WINDOWS {
        let stop = AtomicBool::new(false);
        let tid = AtomicI32::new(0);
        std::thread::scope(|sc| {
            let own = thread_cpu_ns();
            let s = probes.start_marked(SectionClock::Process, None, i % 2 == 1);
            let own_start = thread_cpu_ns();
            sc.spawn(|| {
                tid.store(own_tid(), Ordering::Release);
                while !stop.load(Ordering::Relaxed) {
                    std::hint::spin_loop();
                }
            });
            while tid.load(Ordering::Acquire) == 0 {
                std::thread::yield_now();
            }
            // Not a whole number of ticks.
            let t = mono_ns();
            while mono_ns() < t + 650_000 {
                std::hint::spin_loop();
            }
            let e = probes.end(s);
            let spun = thread_cpu_ns_of(tid.load(Ordering::Acquire)).expect("it is alive");
            let ran = spun + thread_cpu_ns() - own_start;
            let since = mono_ns() - e.t1;
            stop.store(true, Ordering::Relaxed);
            assert!(own <= own_start);
            // Both threads ran at most `since` each after the end; 2 µs of
            // truncation in each of the two readings.
            short.push(ran.saturating_sub(2 * since + 4_000 + e.resources.cpu.unwrap().cpu_ns()));
        });
    }
    let mean = short.iter().sum::<u64>() / WINDOWS as u64;
    assert!(mean <= 50_000, "mean shortfall {mean} ns: {short:?}");
}

/// rmp #348: the user-space instructions an empty window counts do not
/// depend on how many threads are alive. Before, both edges' reads of the
/// other threads' clocks were between the two counter readings, about 49
/// instructions per thread and edge.
#[test]
fn hardware_counters_do_not_count_the_other_threads_reads() {
    let hw = HwCounters::open();
    if let Err(e) = &hw {
        eprintln!("not checked: {e}");
        return;
    }
    let probes = probes(hw);
    for off_cpu in [false, true] {
        let median = || {
            let mut v: Vec<u64> = (0..101)
                .map(|_| {
                    let s = probes.start_marked(SectionClock::Process, None, off_cpu);
                    probes.end(s).resources.hw.unwrap().values[1].count
                })
                .collect();
            v.sort_unstable();
            v[v.len() / 2]
        };
        let alone = median();
        let stop = AtomicBool::new(false);
        let with = std::thread::scope(|sc| {
            let blocked: Vec<_> = (0..24)
                .map(|_| {
                    sc.spawn(|| {
                        while !stop.load(Ordering::Acquire) {
                            std::thread::park();
                        }
                    })
                })
                .collect();
            std::thread::sleep(std::time::Duration::from_millis(20));
            let with = median();
            stop.store(true, Ordering::Release);
            for b in &blocked {
                b.thread().unpark();
            }
            with
        });
        assert!(
            with.abs_diff(alone) <= 200,
            "off_cpu {off_cpu}: {alone} instructions alone, {with} with 24 more threads"
        );
    }
}

/// rmp #347: the most CPU another running thread adds to a window is
/// measured at every window, recorded and printed, with its sign.
#[test]
fn the_cpu_of_other_threads_at_the_edges_is_disclosed() {
    let probes = probes(Err("off in this test".to_owned()));
    let t = mono_ns();
    let s = probes.start_with(SectionClock::Thread);
    let e = probes.end(s);
    assert!(e.edge_gap_ns > 0 && e.edge_gap_ns < mono_ns() - t);
    let work = Scratch::ram("b347");
    let text = "print.props=false\nlog.step=0\n{ \"W\" Wait(0s) } : 3\nRepSumByName\n";
    let r = support::bin("b347", text, work.path(), &[], &[]);
    assert!(r.ok, "{}", r.all());
    let end = r.lines.iter().find(|l| l["type"] == "end").unwrap();
    let gap = &end["framework_between_runs"]["edge_gap_ns"];
    let of = |k: &str| gap[k].as_u64().unwrap();
    assert!(0 < of("p50") && of("p50") <= of("p90") && of("p90") <= of("max"));
    let line = r
        .stdout
        .lines()
        .find(|l| l.starts_with("other threads at the window edges (measured"))
        .unwrap_or_else(|| panic!("{}", r.all()));
    assert!(line.contains("at most median +"), "{line}");
    assert!(line.contains("always too much, never subtracted"), "{line}");
    assert!(
        r.stdout.contains("larger with perf.counters=true"),
        "{}",
        r.all()
    );
}
