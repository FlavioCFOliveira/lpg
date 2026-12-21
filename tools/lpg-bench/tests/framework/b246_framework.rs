//! Sprint 12 batch A (rmp #246, #248, #265, #272, #275): framework work is
//! measured as its own figure and kept out of the measured code's figures;
//! peaks are reported above the run's start; thread creations are counted.

use std::sync::Arc;

use lpg_bench::Benchmark;
use lpg_bench::probes::alloc;

use crate::support::{self, Log, Scratch, add, stats_of};

const P: &str = "print.props=false\nlog.step=0\n";
const N: usize = 1 << 16;

fn alloc_task(reg: &mut lpg_bench::task::Registry, log: &Arc<Log>) {
    add(reg, log, "Alloc", |_, _| {
        let v: Vec<u8> = Vec::with_capacity(N);
        std::hint::black_box(&v);
        drop(v);
        Ok(1)
    });
}

/// rmp #246: a sequence's allocation count and bytes are exactly the sum
/// of its children's, although its window holds their set-up, tear-down,
/// hooks, probes and statistics: those are the framework's allocations,
/// reported as their own figure. Allocations made inside a probe call are
/// not counted in the window that encloses it.
#[test]
fn a_sequence_counts_its_childrens_allocations_and_no_framework_work() {
    let log = Arc::new(Log::default());
    let mut reg = support::registry(&log);
    alloc_task(&mut reg, &log);
    let mut b = Benchmark::from_text(
        &format!("{P}{{ \"S\" Alloc }} : 8\n"),
        &[],
        &reg,
        support::opts(1),
    )
    .unwrap();
    b.execute().unwrap();
    let kids = stats_of(&b, "Alloc");
    assert_eq!(kids.len(), 8);
    let (mut count, mut bytes) = (0, 0);
    for k in &kids {
        let a = k.resources.alloc.as_ref().unwrap();
        assert!(a.bytes >= N as u64, "{a:?}");
        assert_eq!((a.framework_count, a.framework_bytes), (0, 0), "{a:?}");
        count += a.count;
        bytes += a.bytes;
    }
    let s = &stats_of(&b, "S_8")[0];
    let a = s.resources.alloc.as_ref().unwrap();
    assert_eq!((a.count, a.bytes), (count, bytes), "{a:?}");
    assert!(a.framework_count > 0 && a.framework_bytes > 0, "{a:?}");

    // A probe pair opened inside a window, in the measured mode, adds
    // nothing to that window's count: the probes count aside.
    let p = b.run_data().probes();
    let outer = p.start();
    {
        let _m = alloc::measured();
        let inner = p.start();
        drop(p.end(inner));
    }
    let e = p.end(outer);
    let a = e.resources.alloc.unwrap();
    assert_eq!((a.count, a.bytes), (0, 0), "{a:?}");
    assert!(a.framework_count > 0, "{a:?}");
}

/// rmp #272: a sequence's `framework` figure holds two measured sections
/// per child run (before and after the child's window), and one for the
/// release of its tasks at its end (rmp #291); a task run holds none; the per-run figures of the report header count every recorded
/// run, and each run's figure covers the gap to its sibling.
#[test]
fn framework_sections_are_measured_per_child() {
    let (b, _, _) = support::run(&format!("{P}{{ \"S\" Count }} : 6\n"), 1);
    let s = &stats_of(&b, "S_6")[0];
    let f = s.resources.framework.as_ref().unwrap();
    assert_eq!((f.runs, f.sections), (6, 13), "{f:?}");
    assert!(f.elapsed_ns > 0, "{f:?}");
    let kids = stats_of(&b, "Count");
    for k in &kids {
        let f = k.resources.framework.as_ref().unwrap();
        assert_eq!((f.runs, f.sections, f.elapsed_ns), (0, 0, 0), "{f:?}");
    }
    // Inside the sequence's window: its children's windows plus their
    // framework sections, on its one thread.
    let inside: u64 = kids.iter().map(|k| k.elapsed_ns).sum::<u64>() + f.elapsed_ns;
    assert!(inside <= s.elapsed_ns, "{inside} > {}", s.elapsed_ns);
    let fr = b.run_data().framework_runs();
    assert_eq!(fr.runs(), 7);
    let text = fr.text();
    assert!(text.contains("over 7 runs"), "{text}");
}

/// rmp #275: a run's peak above its start is exactly what it allocated at
/// its highest, and the start level is reported beside it.
#[test]
fn the_peak_above_the_start_is_the_runs_own() {
    let log = Arc::new(Log::default());
    let mut reg = support::registry(&log);
    alloc_task(&mut reg, &log);
    // Allocated before the run: live at its start, not in its peak.
    let keep: Vec<u8> = vec![1; 4 * N];
    let mut b = Benchmark::from_text(&format!("{P}Alloc\n"), &[], &reg, support::opts(1)).unwrap();
    b.execute().unwrap();
    std::hint::black_box(&keep);
    let s = &stats_of(&b, "Alloc")[0];
    let a = s.resources.alloc.as_ref().unwrap();
    assert!(a.peak_available);
    assert!(a.start_bytes >= 4 * N as u64, "{a:?}");
    // The logging task's own bookkeeping allocates a little besides the
    // N bytes: the peak above the start is N plus at most that.
    assert!(a.peak_above_start() >= N as u64, "{a:?}");
    assert!(a.peak_above_start() <= N as u64 + 4096, "{a:?}");
    let m = s.resources.memory.as_ref().unwrap();
    assert!(m.start_rss_kib > 0 && m.hwm_kib >= m.start_rss_kib, "{m:?}");
}

/// rmp #265: the work directory is walked at the end of sequences and of
/// tasks at depth 0 or 1; deeper task runs report the space unavailable
/// with the reason, never a stale or estimated value.
#[test]
fn space_is_measured_at_sequence_ends_or_unavailable() {
    let dir = Scratch::ram("b246-space");
    std::fs::write(dir.path().join("f"), [0u8; 100]).unwrap();
    let log = Arc::new(Log::default());
    let reg = support::registry(&log);
    let mut o = support::opts(1);
    o.work_dir = Some(dir.path().to_path_buf());
    let mut b = Benchmark::from_text(
        &format!("{P}Count\n{{ \"Outer\" {{ \"S\" CountA }} : 2 }}\n"),
        &[],
        &reg,
        o,
    )
    .unwrap();
    b.execute().unwrap();
    assert_eq!(
        *stats_of(&b, "Count")[0].resources.space.as_ref().unwrap(),
        100
    );
    assert_eq!(
        *stats_of(&b, "S_2")[0].resources.space.as_ref().unwrap(),
        100
    );
    assert_eq!(
        *stats_of(&b, "Outer")[0].resources.space.as_ref().unwrap(),
        100
    );
    for s in stats_of(&b, "CountA") {
        assert_eq!(
            s.resources.space.as_ref().err().map(String::as_str),
            Some(lpg_bench::probes::SPACE_NOT_MEASURED)
        );
    }
}

/// rmp #248: with `probe.spawns=true` the threads a run creates are
/// counted exactly; off (the default), the figure is unavailable with the
/// reason.
#[test]
fn thread_creations_are_counted_per_run() {
    let log = Arc::new(Log::default());
    let mut reg = support::registry(&log);
    add(&mut reg, &log, "Spawn3", |_, _| {
        for _ in 0..3 {
            std::thread::spawn(|| {}).join().unwrap();
        }
        Ok(1)
    });
    let mut b = Benchmark::from_text(
        &format!("{P}probe.spawns=true\nSpawn3\nCount\n"),
        &[],
        &reg,
        support::opts(1),
    )
    .unwrap();
    b.execute().unwrap();
    if let Err(e) = b.run_data().probes().spawns_status() {
        // Unprivileged perf events are refused above paranoid level 2.
        assert!(
            e.contains("perf_event_paranoid = 3") || e.contains("= 4"),
            "{e}"
        );
        eprintln!("skipped: {e}");
        return;
    }
    assert_eq!(stats_of(&b, "Spawn3")[0].resources.spawns, Ok(3));
    assert_eq!(stats_of(&b, "Count")[0].resources.spawns, Ok(0));
}

#[test]
fn thread_creations_are_off_by_default() {
    let (b, _, _) = support::run(&format!("{P}Count\n"), 1);
    assert_eq!(
        stats_of(&b, "Count")[0].resources.spawns,
        Err("probe.spawns is off".to_owned())
    );
}
