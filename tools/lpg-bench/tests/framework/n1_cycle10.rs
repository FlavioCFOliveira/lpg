//! Batch N (rmp #331 to #335): the off-CPU edges' reads next to the
//! window's clocks, the libc totals of `compare --profile heap`, std's
//! start-up allocations counted as measured, and the end-of-run sections
//! from one pass over the spool.

use std::sync::mpsc::sync_channel;

use lpg_bench::Benchmark;
use lpg_bench::competition::{ProfileReport, SideProfile};
use lpg_bench::probes::{mono_ns, offcpu, procfs, thread_cpu_ns, thread_cpu_ns_of};
use lpg_bench::task::Registry;
use serde_json::json;

use crate::support::{self, Scratch, stats_of};

const P: &str = "print.props=false\nlog.step=0\n";

/// Spins until this thread has run `ns` of CPU (its own clock).
fn spin_cpu(ns: u64) {
    let end = thread_cpu_ns() + ns;
    let mut x = 0u64;
    while thread_cpu_ns() < end {
        x = std::hint::black_box(x.wrapping_add(1));
    }
}

/// Waits until the thread `tid` is asleep, its CPU clock still over
/// 100 µs. For the process's main thread: libtest's, which
/// spawned this test's thread and then blocks until the test ends. Under
/// load it can still be finishing the spawn when the test opens a
/// window, and its CPU then advances inside it (rmp #339 FINDING:
/// 9.96 µs in a 5 ms window, `others` 2). For a thread that has just
/// reported its work done, which still runs until it blocks (rmp #331:
/// 23 of 480 runs under load counted it, rightly, in the window opened
/// meanwhile). The state is the field after
/// the last `)` of `/proc/self/task/<tid>/stat` (proc(5)).
fn wait_until_asleep(tid: i32) {
    let path = format!("/proc/self/task/{tid}/stat");
    let until = mono_ns() + 10_000_000_000;
    loop {
        let stat = std::fs::read_to_string(&path).unwrap();
        let state = stat[stat.rfind(')').unwrap() + 1..]
            .trim_start()
            .chars()
            .next();
        let cpu = thread_cpu_ns_of(tid);
        std::thread::sleep(std::time::Duration::from_micros(100));
        if state == Some('S') && thread_cpu_ns_of(tid) == cpu {
            return;
        }
        assert!(mono_ns() < until, "thread {tid} is not asleep: {stat}");
    }
}

/// rmp #331: the off-CPU edges read lpg's threads' CPU clocks next to the
/// window's clocks: at the start after the listing and every other probe,
/// just before `getrusage` (`offcpu::read_start_clocks`), at the end first
/// thing after the end clock (`offcpu::read_end_clocks`). A thread that
/// runs only between the start listing and those reads, or only after the
/// end reads (the late-thread case of rmp #330 FINDING 2910: `lpg-gc`
/// running just after the end clock) did not run in the window, and is
/// not counted; the old edges read its clock at the listing and again
/// after the other probes, so its clock advanced and it was counted for
/// the whole window. A thread that runs 2 ms inside the window is counted.
#[test]
fn a_thread_running_only_outside_the_edge_reads_is_not_counted() {
    offcpu::register_current();
    let (go, rx) = sync_channel::<u64>(0);
    let (done_tx, done) = sync_channel::<i32>(0);
    let late = std::thread::Builder::new()
        .name("late".to_owned())
        .spawn(move || {
            while let Ok(ns) = rx.recv() {
                spin_cpu(ns);
                if done_tx
                    .send(rustix::thread::gettid().as_raw_nonzero().get())
                    .is_err()
                {
                    break;
                }
            }
        })
        .unwrap();
    // Listed at both edges: started well before the window.
    go.send(1_000).unwrap();
    let tid = done.recv().unwrap();
    wait_until_asleep(tid);
    wait_until_asleep(i32::try_from(std::process::id()).unwrap());
    let mut a = offcpu::read_start().unwrap();
    // 30 µs of CPU after the listing, before the start reads.
    go.send(30_000).unwrap();
    done.recv().unwrap();
    wait_until_asleep(tid);
    offcpu::read_start_clocks(&mut a);
    let t0 = mono_ns();
    std::thread::sleep(std::time::Duration::from_millis(5));
    let t1 = mono_ns();
    offcpu::read_end_clocks(&mut a);
    // 30 µs of CPU after the end reads, before the end edge's listing.
    go.send(30_000).unwrap();
    done.recv().unwrap();
    let z = offcpu::read_end(&a).unwrap();
    let d = offcpu::delta(&a, &z, (t0, t1), procfs::thread_name, |_| None).unwrap();
    assert_eq!((d.others, d.others_ns, d.edge_ns), (0, 0, 0), "{d:?}");
    wait_until_asleep(tid);
    // 2 ms inside the window: counted, with gaps far below its run.
    let mut a = offcpu::read_start().unwrap();
    offcpu::read_start_clocks(&mut a);
    let t0 = mono_ns();
    go.send(2_000_000).unwrap();
    done.recv().unwrap();
    let t1 = mono_ns();
    offcpu::read_end_clocks(&mut a);
    let z = offcpu::read_end(&a).unwrap();
    let d = offcpu::delta(&a, &z, (t0, t1), procfs::thread_name, |_| None).unwrap();
    assert_eq!(d.others, 1, "{d:?}");
    assert!(d.edge_ns > 0 && d.edge_ns < 2_000_000, "{d:?}");
    // OFF = the window less the run (at least 2 ms of CPU).
    assert!(d.others_ns <= (t1 - t0) - 2_000_000, "{d:?}");
    drop(go);
    late.join().unwrap();
}

fn side(name: &str, hotspots: Result<serde_json::Value, String>) -> SideProfile {
    SideProfile {
        name: name.to_owned(),
        dir: format!("/r/{name}-profile"),
        log: format!("/r/{name}-profile.log"),
        hotspots,
        warnings: Vec::new(),
    }
}

/// rmp #332: `compare --profile heap` prints, on each competitor's task
/// line, the allocations outside Rust's global allocator that the
/// profiled process's `hotspots.json` holds for that task (its keys as
/// `attrib::hot` writes them; the `commit-small.alg` figures of rmp #330
/// FINDING 2914), and keeps them in the JSON; a profile without them
/// says so.
#[test]
fn compare_heap_profiles_show_the_libc_totals_of_each_side() {
    let task = |outside: Option<(u64, u64)>| {
        let mut t = json!({ "task": "Seq", "allocations": 655_899, "bytes": 65_200_000,
            "framework_allocations": 10_941, "framework_bytes": 1_000,
            "by_bytes": [["site", 10]], "by_count": [["site", 1]] });
        if let Some((n, b)) = outside {
            t["outside_allocations"] = json!(n);
            t["outside_bytes"] = json!(b);
        }
        t
    };
    let b = json!({ "profiler": "heap", "tasks": [task(Some((754, 5_049_808)))] });
    let c = json!({ "profiler": "heap", "tasks": [task(Some((15, 492_240)))] });
    let p = ProfileReport {
        profiler: "heap".to_owned(),
        seed: "0x5".to_owned(),
        inline_note: lpg_bench::profile::HEAP_INLINE_NOTE.to_owned(),
        sides: [
            side("baseline", Ok(b.clone())),
            side("candidate", Ok(c.clone())),
        ],
    };
    let t = p.text();
    let line = t
        .lines()
        .find(|l| l.contains("Task Seq:"))
        .unwrap_or_else(|| panic!("{t}"));
    for (h, who) in [(&b, "baseline"), (&c, "candidate")] {
        let x = &h["tasks"][0];
        let want = format!(
            "outside Rust's global allocator (libc's own), apart: {} allocations, {} B",
            x["outside_allocations"], x["outside_bytes"]
        );
        assert!(line.contains(&want), "{who}: {want} not in {line}");
    }
    assert!(p.markdown().contains("5049808 B"), "{}", p.markdown());
    let j = p.json();
    assert_eq!(j["tasks"][0]["baseline"]["outside_allocations"], 754);
    assert_eq!(j["tasks"][0]["candidate"]["outside_bytes"], 492_240);
    // A profile from before rmp #328: no outside totals, said so.
    let old = json!({ "profiler": "heap", "tasks": [task(None)] });
    let p = ProfileReport {
        profiler: "heap".to_owned(),
        seed: "0x5".to_owned(),
        inline_note: lpg_bench::profile::HEAP_INLINE_NOTE.to_owned(),
        sides: [
            side("baseline", Ok(old.clone())),
            side("candidate", Ok(old)),
        ],
    };
    let t = p.text();
    assert!(
        t.contains("apart: n/a (the profile's hotspots.json holds no outside totals)"),
        "{t}"
    );
}

/// rmp #333: a background task started by a serial sequence while its
/// earlier background tasks still run starts its thread while measured
/// code runs elsewhere, so std's start-up allocations on it (a node of
/// std's map of thread stacks, when the map splits) count as measured. No
/// code of lpg runs in the block, so every measured allocation of the
/// sequence's row is such a start-up, and the row says how many and how
/// many bytes (`threadStartUp`); 40 threads alive at once split the map
/// at least once after the first spawn. A block whose only background
/// task starts while nothing else runs counts none.
#[test]
fn start_up_allocations_counted_as_measured_are_disclosed() {
    let text = format!(
        "{P}{{ \"BM\" {{ \"BB\" Wait(0s) }} : * : 2000/sec & {{ \"BF\" Wait(0s) }} : 5 }} : 40\n\
         {{ \"One\" {{ \"OB\" Wait(0s) }} : 5 & {{ \"OF\" Wait(0s) }} : 5 }} : 1\nRepSumByName\n"
    );
    let (b, _, _) = support::run(&text, 1);
    let s = &stats_of(&b, "BM_40")[0];
    let a = s.resources.alloc.as_ref().unwrap();
    assert!(a.start_up_count >= 1, "{a:?}");
    assert_eq!(
        (a.count, a.bytes),
        (a.start_up_count, a.start_up_bytes),
        "every measured allocation of the block is a start-up: {a:?}"
    );
    let one = &stats_of(&b, "One")[0];
    let o = one.resources.alloc.as_ref().unwrap();
    assert_eq!((o.start_up_count, o.start_up_bytes), (0, 0), "{o:?}");
    let all = b.run_data().points().task_stats();
    let r = lpg_bench::report::compute(lpg_bench::report::Kind::SumByName, None, &all);
    let rep = lpg_bench::report::render(&r, b.run_data());
    let row = rep
        .lines()
        .find(|l| l.starts_with("BM_40 "))
        .unwrap_or_else(|| panic!("{rep}"));
    assert!(
        row.contains(&format!(
            "threadStartUp: {} allocations, {} B",
            a.start_up_count, a.start_up_bytes
        )),
        "{row}"
    );
    assert!(rep.contains("threadStartUp: N allocations, B B ="), "{rep}");
}

/// rmp #335: the end-of-run sections built from one pass over the spool
/// (the cache sums and the panels' shapes together) are byte for byte the
/// sections the cache diagnosis and the attribution build with their own
/// passes, text and JSON, on a run of a real lpg graph with a
/// `ClearStats` (so that the archive and the current runs differ), a
/// parallel block and the residency probe.
#[test]
fn one_pass_sections_equal_the_separate_passes() {
    let work = Scratch::ram("n1-sections");
    let mut text = support::synthetic(2_000, 4_000);
    text.push_str(
        "cache.residency=true\nCreateDatabase\nBulkImport\n\
         { \"Scan\" ScanLabel(label=N) } : 3\nClearStats\n{ \"Scan2\" ScanLabel(label=N) } : 2\n\
         [ \"Par\" ScanLabel(label=N) ] : 2\nCloseDatabase\n",
    );
    let mut b = Benchmark::from_text(
        &text,
        &[],
        &Registry::builtin(),
        support::opts_in(1, work.path()),
    )
    .unwrap();
    b.execute().unwrap();
    let run = b.run_data();
    let ((ct, cj), (at, aj, ao)) = lpg_bench::attrib::sections(run);
    let (ct2, cj2) = lpg_bench::cache::section(run);
    let (at2, aj2, ao2) = lpg_bench::attrib::section(run);
    assert!(ct.contains("Scan2") && !ct.contains("unavailable"), "{ct}");
    assert!(at.contains("Par_2"), "{at}");
    assert_eq!(ct, ct2);
    assert_eq!(cj.to_string(), cj2.to_string());
    assert_eq!(at, at2);
    assert_eq!(aj.to_string(), aj2.to_string());
    let opp = |o: &[lpg_bench::attrib::Opportunity]| -> Vec<(String, u64, Vec<String>)> {
        o.iter()
            .map(|x| (x.task.clone(), x.cost_ns, x.lines.clone()))
            .collect()
    };
    assert_eq!(opp(&ao), opp(&ao2));
}
