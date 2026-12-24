//! rmp #115: the probes report exact figures for known work.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use lpg_bench::Benchmark;

use crate::support::{self, Log, Scratch, add, stats_of};

const P: &str = "print.props=false\nlog.step=0\n";
const N: usize = 1 << 20;

/// Allocating a known number of bytes reports exactly that total, count
/// and peak (peak = live bytes when the task started + N; mod-alloc's
/// window peak is the process's live high-water mark).
#[test]
fn allocation_figures_are_exact() {
    // A raw task: the logging test tasks allocate themselves.
    #[derive(Clone)]
    struct Alloc(Arc<AtomicU64>);
    impl lpg_bench::task::PerfTask for Alloc {
        fn do_logic(
            &mut self,
            _: &mut lpg_bench::task::TaskCtx<'_>,
        ) -> Result<u64, lpg_bench::task::TaskError> {
            self.0.store(
                lpg_bench::ALLOCATOR.snapshot().current_bytes,
                Ordering::SeqCst,
            );
            let v: Vec<u8> = Vec::with_capacity(N);
            std::hint::black_box(&v);
            drop(v);
            Ok(1)
        }
        fn clone_task(&self) -> Box<dyn lpg_bench::task::PerfTask> {
            Box::new(self.clone())
        }
    }
    let base = Arc::new(AtomicU64::new(0));
    let b2 = Arc::clone(&base);
    let mut reg = lpg_bench::task::Registry::builtin();
    reg.register("Alloc", move |_| {
        Ok(Box::new(Alloc(Arc::clone(&b2))) as Box<dyn lpg_bench::task::PerfTask>)
    });
    let mut b = Benchmark::from_text(&format!("{P}Alloc\n"), &[], &reg, support::opts(1)).unwrap();
    b.execute().unwrap();
    let s = &stats_of(&b, "Alloc")[0];
    let a = s.resources.alloc.as_ref().unwrap();
    assert_eq!(a.count, 1, "{a:?}");
    assert_eq!(a.bytes, N as u64, "{a:?}");
    assert_eq!(a.freed_bytes, N as u64, "{a:?}");
    assert_eq!(a.live_blocks, 0, "{a:?}");
    assert!(a.peak_available);
    assert_eq!(
        a.peak_bytes,
        base.load(Ordering::SeqCst) + N as u64,
        "{a:?}"
    );
}

/// Writing and syncing a known pattern through the counting `Storage`
/// reports the exact operations, bytes and syncs by file kind, and
/// `wchar` grows by at least the bytes written.
#[test]
fn counting_storage_is_exact() {
    let dir = Scratch::ram("probe-storage");
    let log = Arc::new(Log::default());
    let mut reg = support::registry(&log);
    let d = dir.path().to_path_buf();
    add(&mut reg, &log, "Write", move |ctx, _| {
        let st = ctx.run.storage();
        let io = |e: std::io::Error| lpg_bench::task::TaskError::Failed(e.to_string());
        let data = st.create(&d.join("data-1")).map_err(io)?;
        let wal = st.create(&d.join("wal-1-0")).map_err(io)?;
        let page = vec![0xa5u8; 4096];
        for i in 0..3 {
            data.write_at(&page, i * 4096).map_err(io)?;
        }
        wal.write_at(&page[..100], 0).map_err(io)?;
        data.sync_data().map_err(io)?;
        data.sync_data().map_err(io)?;
        wal.sync_data().map_err(io)?;
        let mut buf = vec![0u8; 4096];
        let n = data.read_at(&mut buf, 4096).map_err(io)?;
        assert_eq!(n, 4096);
        st.sync_dir(&d).map_err(io)?;
        Ok(1)
    });
    let mut o = support::opts(1);
    o.work_dir = Some(dir.path().to_path_buf());
    let mut b = Benchmark::from_text(&format!("{P}Write\n"), &[], &reg, o).unwrap();
    b.execute().unwrap();
    let s = &stats_of(&b, "Write")[0];
    let c = s.resources.storage.as_ref().unwrap();
    let data = c.kinds[0];
    let wal = c.kinds[1];
    assert_eq!(
        (data.writes, data.write_bytes, data.syncs),
        (3, 3 * 4096, 2),
        "{c:?}"
    );
    assert_eq!((data.reads, data.read_bytes), (1, 4096));
    assert_eq!(
        (wal.writes, wal.write_bytes, wal.syncs, wal.reads),
        (1, 100, 1, 0)
    );
    assert!(c.kinds[2..].iter().all(|k| *k == Default::default()));
    assert_eq!(c.sync_dir, 1);
    assert_eq!(c.operations(), 5);
    assert_eq!(c.syncs(), 4);
    let io = s.resources.io.as_ref().unwrap();
    assert!(io.wchar >= 3 * 4096 + 100, "wchar {}", io.wchar);
    assert!(io.syscw >= 4);
    // Space after the task: the two files.
    assert_eq!(*s.resources.space.as_ref().unwrap(), 3 * 4096 + 100);
}

/// The calling thread's CPU time, µs (`CLOCK_THREAD_CPUTIME_ID`).
fn thread_cpu_us() -> i64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
    t.tv_sec * 1_000_000 + t.tv_nsec / 1000
}

/// A busy loop of 50 ms of its own thread CPU reports at least that CPU
/// and at least 100 times the thread CPU of a 50 ms sleep (rmp #115 AC);
/// every figure holds at least the task's own thread CPU; the sleep reports
/// voluntary context switches.
///
/// rmp #215: the loop does a fixed amount of CPU work, not a fixed elapsed
/// time, so that the scheduler cannot shrink it under load (15–50 ms of CPU
/// in 50 ms measured on oversubscribed cores). The sleep's reported figure
/// is process-wide and holds the probe residual inside the window (up to
/// ~250 µs measured beside the full suite) besides the sleep's own CPU
/// (7–51 µs), so the 100× bound applies to the sleep's thread CPU and the
/// reported figure is held to 10×.
#[test]
fn busy_loop_versus_sleep_cpu() {
    const WORK_US: i64 = 50_000;
    let log = Arc::new(Log::default());
    let mut reg = support::registry(&log);
    let own = Arc::new([AtomicU64::new(0), AtomicU64::new(0)]);
    let o = Arc::clone(&own);
    add(&mut reg, &log, "BusyCpu", move |_, _| {
        let t0 = thread_cpu_us();
        let mut x = 0u64;
        while thread_cpu_us() - t0 < WORK_US {
            x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1));
        }
        o[0].store((thread_cpu_us() - t0).unsigned_abs(), Ordering::SeqCst);
        Ok(1)
    });
    let o = Arc::clone(&own);
    add(&mut reg, &log, "SleepCpu", move |_, _| {
        let t0 = thread_cpu_us();
        std::thread::sleep(std::time::Duration::from_millis(50));
        o[1].store((thread_cpu_us() - t0).unsigned_abs(), Ordering::SeqCst);
        Ok(1)
    });
    let mut b = Benchmark::from_text(
        &format!("{P}BusyCpu\nSleepCpu\n"),
        &[],
        &reg,
        support::opts(1),
    )
    .unwrap();
    b.execute().unwrap();
    let cpu = |name: &str| {
        let s = &stats_of(&b, name)[0];
        let c = s.resources.cpu.as_ref().unwrap();
        ((c.user_us + c.sys_us).unsigned_abs(), c.nvcsw, s.elapsed_ns)
    };
    let (busy, _, be) = cpu("BusyCpu");
    let (sleep, vcsw, se) = cpu("SleepCpu");
    let (busy_own, sleep_own) = (own[0].load(Ordering::SeqCst), own[1].load(Ordering::SeqCst));
    println!("busy {busy} µs (own {busy_own}), sleep {sleep} µs (own {sleep_own})");
    assert!(be >= 50_000_000 && se >= 50_000_000, "{be} ns, {se} ns");
    // Each getrusage reading is truncated to the µs: the difference of two
    // may be 1 µs below the thread CPU inside it.
    assert!(
        busy_own >= WORK_US.unsigned_abs() && busy + 1 >= busy_own,
        "busy {busy} µs, own {busy_own} µs"
    );
    assert!(
        sleep + 1 >= sleep_own,
        "sleep {sleep} µs, own {sleep_own} µs"
    );
    assert!(
        busy >= 100 * sleep_own.max(1),
        "busy {busy} µs, sleep own {sleep_own} µs"
    );
    assert!(busy >= 10 * sleep, "busy {busy} µs, sleep {sleep} µs");
    assert!(vcsw >= 1, "a sleep switches voluntarily");
}

/// The calibration measures and prints each probe's cost and resolution;
/// a run shorter than 100 empty probe intervals is flagged `batch`.
#[test]
fn calibration_prints_each_probe() {
    // A raw no-op task: the logging test tasks allocate inside their run.
    #[derive(Clone)]
    struct Noop;
    impl lpg_bench::task::PerfTask for Noop {
        fn do_logic(
            &mut self,
            _: &mut lpg_bench::task::TaskCtx<'_>,
        ) -> Result<u64, lpg_bench::task::TaskError> {
            Ok(1)
        }
        fn clone_task(&self) -> Box<dyn lpg_bench::task::PerfTask> {
            Box::new(Noop)
        }
    }
    let log = Arc::new(Log::default());
    let mut reg = support::registry(&log);
    reg.register("Noop", |_| {
        Ok(Box::new(Noop) as Box<dyn lpg_bench::task::PerfTask>)
    });
    let mut b = Benchmark::from_text(
        &format!("{P}{{ Noop }} : 5\nBusy\n"),
        &[],
        &reg,
        support::opts(1),
    )
    .unwrap();
    b.execute().unwrap();
    let c = b.run_data().calibration();
    let text = c.text();
    println!("{text}");
    for f in [
        c.timer_pair_ns,
        c.timer_resolution_ns,
        c.rusage_ns,
        c.status_ns,
        c.io_ns,
        c.alloc_pair_ns,
        c.empty_interval_ns,
        c.probe_pair_ns,
    ] {
        assert!(f > 0, "{c:?}");
    }
    for name in ["timer", "resolution", "getrusage", "status", "io", "alloc"] {
        assert!(text.contains(name), "{name} missing from:\n{text}");
    }
    assert!(text.contains(&c.timer_pair_ns.to_string()));
    let j = c.json();
    assert_eq!(j["timer_pair_ns"], c.timer_pair_ns);
    assert!(c.needs_batching(c.empty_interval_ns * 100 - 1));
    assert!(!c.needs_batching(c.empty_interval_ns * 100));
    assert!(
        stats_of(&b, "Noop").iter().all(|s| s.needs_batching),
        "a no-op task is flagged"
    );
    assert!(!stats_of(&b, "Busy")[0].needs_batching);
}

/// Hardware counters: non-zero instructions for a busy loop, or the exact
/// reason they are unavailable.
#[test]
fn hardware_counters_or_reason() {
    let (b, _, _) = support::run(&format!("{P}perf.counters=true\nBusy\nRepAll\n"), 1);
    let s = &stats_of(&b, "Busy")[0];
    match (b.run_data().probes().hw_status(), s.resources.hw.clone()) {
        (Ok(()), Ok(h)) => {
            let names: Vec<&str> = lpg_bench::probes::hw::EVENTS.iter().map(|e| e.0).collect();
            let i = names
                .iter()
                .position(|n| n.contains("instructions"))
                .unwrap();
            println!("hardware counters: {:?}", h.values);
            assert!(h.values[i].count > 0, "{h:?}");
        }
        (Err(e), _) | (Ok(()), Err(e)) => {
            println!("unavailable: {e}");
            assert!(
                e.contains("perf_event_open") || e.contains("perf_event_paranoid"),
                "{e}"
            );
        }
    }
    let off = support::run(&format!("{P}Busy\n"), 1).0;
    let e = off.run_data().probes().hw_status().unwrap_err();
    assert!(e.contains("perf.counters is off"), "{e}");
}

/// The /proc parsers read the fields they name.
#[test]
fn proc_parsers() {
    let io = lpg_bench::probes::procfs::parse_io(
        "rchar: 1\nwchar: 2\nsyscr: 3\nsyscw: 4\nread_bytes: 5\nwrite_bytes: 6\ncancelled_write_bytes: 7\n",
    )
    .unwrap();
    assert_eq!(
        (
            io.rchar,
            io.wchar,
            io.syscr,
            io.syscw,
            io.read_bytes,
            io.write_bytes
        ),
        (1, 2, 3, 4, 5, 6)
    );
    let m = lpg_bench::probes::procfs::parse_status(
        "Name:\tx\nVmHWM:\t  2048 kB\nVmRSS:\t  1024 kB\nThreads:\t7\n",
    )
    .unwrap();
    assert_eq!((m.rss_kib, m.hwm_kib, m.threads), (1024, 2048, 7));
}

/// rmp #122 DECISION: the calibration measures the counting allocator's
/// overhead per allocation (counted minus uncounted, one thread and
/// several), and every report prints it beside the figures it inflates:
/// the `allocProbe[ms]` column of the sum reports (allocations × the
/// overhead) and the overhead line.
#[test]
fn counting_overhead_is_calibrated_and_printed() {
    #[derive(Clone)]
    struct Allocs;
    impl lpg_bench::task::PerfTask for Allocs {
        fn do_logic(
            &mut self,
            _: &mut lpg_bench::task::TaskCtx<'_>,
        ) -> Result<u64, lpg_bench::task::TaskError> {
            for _ in 0..1000 {
                std::hint::black_box(vec![0u8; 64]);
            }
            Ok(1)
        }
        fn clone_task(&self) -> Box<dyn lpg_bench::task::PerfTask> {
            Box::new(Allocs)
        }
    }
    let mut reg = lpg_bench::task::Registry::builtin();
    reg.register("Allocs", |_| {
        Ok(Box::new(Allocs) as Box<dyn lpg_bench::task::PerfTask>)
    });
    let mut b = Benchmark::from_text(
        &format!("{P}{{ Allocs }} : 3\n"),
        &[],
        &reg,
        support::opts(1),
    )
    .unwrap();
    b.execute().unwrap();
    let c = b.run_data().calibration();
    let o = c.alloc_overhead.as_ref().expect("measured while counting");
    for x in [
        o.counted_ns,
        o.uncounted_ns,
        o.counted_mt_ns,
        o.uncounted_mt_ns,
    ] {
        assert!(x.is_finite() && x > 0.0, "{o:?}");
    }
    assert!(o.threads >= 1, "{o:?}");
    assert!(o.per_alloc_ns() >= 0.0 && o.per_alloc_mt_ns() >= 0.0);
    let s = &stats_of(&b, "Allocs")[0];
    let a = s.resources.alloc.as_ref().unwrap();
    assert!(a.count >= 1000, "{a:?}");
    #[allow(clippy::cast_precision_loss)]
    let want = a.count as f64 * o.per_alloc_ns();
    assert!((c.alloc_overhead_of(a.count, false).unwrap() - want).abs() < 1e-6);
    let text = c.text();
    assert!(text.contains("counting allocator overhead:"), "{text}");
    let r = lpg_bench::report::compute(
        lpg_bench::report::Kind::SumByName,
        None,
        stats_of(&b, "Allocs"),
    );
    let rendered = lpg_bench::report::render(&r, b.run_data());
    println!("{rendered}");
    assert!(rendered.contains("allocProbe[ms]"), "{rendered}");
    assert!(
        rendered.contains("counting allocator overhead:"),
        "{rendered}"
    );
    assert!(c.json()["alloc_overhead"]["per_alloc_ns"].is_number());
}

/// `alloc.count=false` times a run without counting: every allocation
/// figure is unavailable with the reason, and there is no counting
/// overhead to print.
#[test]
fn alloc_count_false_turns_counting_off() {
    let mut b = Benchmark::from_text(
        &format!("{P}alloc.count=false\n{{ Busy }} : 2\n"),
        &[],
        &support::registry(&Arc::new(Log::default())),
        support::opts(1),
    )
    .unwrap();
    b.execute().unwrap();
    let c = b.run_data().calibration();
    assert_eq!(
        c.alloc_overhead.as_ref().err().map(String::as_str),
        Some(lpg_bench::probes::alloc::NOT_COUNTED)
    );
    assert!(
        c.text()
            .contains("counting allocator overhead: none: alloc.count=false")
    );
    for s in stats_of(&b, "Busy") {
        assert_eq!(
            s.resources.alloc.as_ref().err().map(String::as_str),
            Some(lpg_bench::probes::alloc::NOT_COUNTED),
            "{:?}",
            s.resources.alloc
        );
    }
    let r = lpg_bench::report::compute(
        lpg_bench::report::Kind::SumByName,
        None,
        stats_of(&b, "Busy"),
    );
    let rendered = lpg_bench::report::render(&r, b.run_data());
    assert!(
        rendered.contains("n/a in alloc[B]: alloc.count=false"),
        "{rendered}"
    );
}

/// The peak resident set size is per run (rmp #217): a run that touches
/// 64 MiB and frees it reports that peak, and the next run, which
/// allocates nothing, does not inherit it. Before, `VmHWM` was the
/// process's peak, so every later run reported the earlier peak.
#[test]
fn peak_rss_is_per_run() {
    const BIG: usize = 64 << 20;
    let log = Arc::new(Log::default());
    let mut reg = support::registry(&log);
    add(&mut reg, &log, "Touch", |_, _| {
        let v = vec![1u8; BIG];
        std::hint::black_box(&v);
        drop(v);
        Ok(1)
    });
    lpg_bench::probes::procfs::peak_per_interval().expect("VmHWM can be reset on Linux");
    let mut b =
        Benchmark::from_text(&format!("{P}Touch\nCount\n"), &[], &reg, support::opts(1)).unwrap();
    b.execute().unwrap();
    let touch = stats_of(&b, "Touch")[0].resources.memory.clone().unwrap();
    let count = stats_of(&b, "Count")[0].resources.memory.clone().unwrap();
    let big = (BIG >> 10) as u64;
    assert!(touch.hwm_kib >= big, "{touch:?}");
    assert!(
        count.hwm_kib + big / 2 < touch.hwm_kib,
        "the second run inherited the first one's peak: {count:?} after {touch:?}"
    );
}

/// The counting allocator is cheap with many threads allocating at once
/// (rmp #217): each thread counts into its own stripe. Before, every
/// allocation and free wrote two shared counters, 455 ns per pair and
/// thread with 8 threads (FINDING 1897); the bound here is 100 ns at 16
/// threads, the median of 11 batches.
#[test]
fn counting_is_cheap_with_sixteen_threads() {
    let p = lpg_bench::probes::alloc::pair_ns;
    let uncounted = p(16, 20_000, 11, false);
    let counted = p(16, 20_000, 11, true);
    println!(
        "16 threads: counted {counted:.1} ns, uncounted {uncounted:.1} ns per pair and thread"
    );
    assert!(counted - uncounted < 100.0, "{counted} - {uncounted}");
}
