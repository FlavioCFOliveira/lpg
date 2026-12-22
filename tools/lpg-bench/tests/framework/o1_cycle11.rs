//! Batch O (rmp #337): std's start-up allocations of framework threads
//! are counted in the window that holds them, or in no figure when an
//! edge cannot tell, and are disclosed wherever a window's allocations
//! are shown (report rows, the attribution panel, `compare.txt`).

use std::sync::mpsc::sync_channel;

use lpg_bench::competition::{
    self, Competitor, InProcess, Metric, ProbeFloor, Report, Sample, Verification, summarize,
};
use lpg_bench::probes::alloc::{self, AllocDelta, START_UP_UNRESOLVED};
use serde_json::json;

use crate::support::{self, stats_of};

const P: &str = "print.props=false\nlog.step=0\n";

/// A thread announced like a framework thread that allocates (as std's
/// start-up does) and signals `allocated`, then waits for `go` before it
/// notes its start-up.
fn starting_thread() -> (
    std::thread::JoinHandle<()>,
    std::sync::mpsc::Receiver<()>,
    std::sync::mpsc::SyncSender<()>,
) {
    let (allocated_tx, allocated) = sync_channel::<()>(0);
    let (go, go_rx) = sync_channel::<()>(0);
    alloc::announce_start_up();
    let t = std::thread::spawn(move || {
        std::hint::black_box(vec![0u8; 64]);
        allocated_tx.send(()).unwrap();
        go_rx.recv().unwrap();
        alloc::note_start_up();
    });
    (t, allocated, go)
}

fn assert_unresolved(d: &AllocDelta) {
    assert_eq!(d.start_up(), Err(START_UP_UNRESOLVED.to_owned()), "{d:?}");
    assert_eq!(
        (
            d.start_up_count,
            d.start_up_bytes,
            d.start_up_unresolved_runs
        ),
        (0, 0, 1),
        "{d:?}"
    );
}

/// rmp #337 (C9-A, #336 FINDING 2970): a thread's start-up allocations
/// precede the count it notes at its first instruction. A window opened
/// between the two does not hold the allocations, and one closed between
/// them holds them without the count: neither gives a start-up figure. A
/// window that holds both the spawn and the note gives the thread's count,
/// which its allocation count holds; a window opened once no announced
/// thread is pending gives 0.
#[test]
fn a_start_up_straddling_a_window_edge_is_counted_in_no_window() {
    // Start edge between the allocations and the note (the shape of
    // FINDING 2970: 0 allocations, 2 start-up allocations).
    let (t, allocated, go) = starting_thread();
    allocated.recv().unwrap();
    let w = alloc::start();
    go.send(()).unwrap();
    t.join().unwrap();
    assert_unresolved(&alloc::end(w).unwrap());

    // End edge between the allocations and the note.
    let w = alloc::start();
    let (t, allocated, go) = starting_thread();
    allocated.recv().unwrap();
    let d = alloc::end(w).unwrap();
    go.send(()).unwrap();
    t.join().unwrap();
    assert_unresolved(&d);

    // Spawn and note inside the window: the thread's own count (its std
    // start-up and the 64 B block), held in the window's figures.
    let w = alloc::start();
    let (t, allocated, go) = starting_thread();
    allocated.recv().unwrap();
    go.send(()).unwrap();
    t.join().unwrap();
    let d = alloc::end(w).unwrap();
    let (n, b) = d.start_up().unwrap();
    assert!(n >= 1 && b >= 64, "{d:?}");
    assert!(n <= d.count && b <= d.bytes, "{d:?}");

    // No announced thread pending: nothing straddles an edge.
    let w = alloc::start();
    let d = alloc::end(w).unwrap();
    assert_eq!(d.start_up(), Ok((0, 0)), "{d:?}");
}

/// rmp #337 (C9-A): over nested parallel blocks whose inner clones start
/// while sibling clones run measured windows (`noop.alg`'s `NO4`), and a
/// rate-paced block, no window gives a start-up figure its allocation
/// figures do not hold; a window that cannot tell gives none.
#[test]
fn no_window_gives_more_start_up_allocations_than_it_holds() {
    let text = format!(
        "{P}{{ \"NO4\" [ \"O4\" [ \"I4\" Wait(0s) ] : 4 ] : 2 }} : 20\n\
         {{ \"RQ\" [ \"P4\" Wait(0s) ] : 4 : 2000/sec }} : 20\n"
    );
    let (b, _, _) = support::run(&text, 1);
    let all = b.run_data().points().task_stats();
    let (mut given, mut unresolved) = (0, 0);
    for s in &all {
        let Ok(a) = &s.resources.alloc else { continue };
        match a.start_up() {
            Ok((n, bytes)) => {
                given += 1;
                assert!(n <= a.count && bytes <= a.bytes, "{}: {a:?}", s.name);
            }
            Err(e) => {
                unresolved += 1;
                assert_eq!(e, START_UP_UNRESOLVED, "{}", s.name);
                assert_eq!((a.start_up_count, a.start_up_bytes), (0, 0), "{a:?}");
            }
        }
    }
    assert!(given > 0, "{given} given, {unresolved} unresolved");
    // The enclosing windows hold every spawn and every note.
    for name in ["NO4", "RQ"] {
        for s in stats_of(&b, name) {
            let a = s.resources.alloc.as_ref().unwrap();
            assert!(a.start_up().is_ok(), "{name}: {a:?}");
        }
    }
}

/// rmp #337 (C9-B, #336 FINDING 2971): the start-up allocations of a
/// block whose background tasks start while earlier ones run (rmp #333)
/// are disclosed with the same figures by the report row, the attribution
/// panel's heap line and `compare.txt`'s allocation rows.
#[test]
fn start_up_allocations_are_disclosed_by_report_panel_and_compare() {
    let text = format!(
        "{P}{{ \"BM\" {{ \"BB\" Wait(0s) }} : * : 2000/sec & {{ \"BF\" Wait(0s) }} : 5 }} : 40\n\
         RepSumByName\n"
    );
    let (b, _, _) = support::run(&text, 1);
    let s = &stats_of(&b, "BM_40")[0];
    let a = s.resources.alloc.as_ref().unwrap();
    let (n, bytes) = a.start_up().unwrap();
    assert!(n >= 1, "{a:?}");
    let text = lpg_bench::report::start_up_text(n, bytes);
    assert_eq!(text, format!("threadStartUp: {n} allocations, {bytes} B"));

    let all = b.run_data().points().task_stats();
    let r = lpg_bench::report::compute(lpg_bench::report::Kind::SumByName, None, &all);
    let rep = lpg_bench::report::render(&r, b.run_data());
    let row = rep.lines().find(|l| l.starts_with("BM_40 ")).unwrap();
    assert!(
        row.contains(&format!("{text} in allocs[#] and alloc[B]")),
        "{row}"
    );

    let panel = lpg_bench::attrib::memory_io_text(s, "x");
    assert!(
        panel.contains(&format!(
            "; {text} in its 1 runs, in the heap figures, not subtracted"
        )),
        "{panel}"
    );

    let params = InProcess {
        warmup_ns: 0,
        warm_skip: 0,
        slow_skip_pct: 0.0,
    };
    let samples: Vec<Sample> = all.iter().map(Sample::from_stats).collect();
    let competitor = |name: &str| Competitor {
        name: name.into(),
        spec: ".".into(),
        build: json!({}),
        sets: Vec::new(),
        params,
        summaries: vec![summarize(&samples, &params); 2],
        warnings: Default::default(),
        tmpfs: false,
        commits: Default::default(),
        probes: vec![ProbeFloor::of(&json!({}), &json!({})); 2],
    };
    let report = Report {
        id: "x".into(),
        alg: "a.alg".into(),
        done: 2,
        iterations: 2,
        static_seed: "0x1".into(),
        seeds: Vec::new(),
        cold: false,
        sets: Vec::new(),
        competitors: [competitor("baseline"), competitor("candidate")],
        verification: Verification::default(),
    };
    let rows = competition::rows(&report.competitors[0], &report.competitors[1]);
    let bm = rows
        .iter()
        .find(|r| r.key == "BM_40" && r.metric == Metric::Allocations)
        .unwrap();
    assert_eq!(bm.start_up, [Ok((n, bytes)), Ok((n, bytes))]);
    let t = report.text();
    for side in ["baseline", "candidate"] {
        assert!(
            t.contains(&format!(
                "{side}: {text} in the kept run with the most, in the figure, not subtracted"
            )),
            "{t}"
        );
    }
    let j = report.json().to_string();
    assert!(
        j.contains(&format!(
            "\"start_up\":[{{\"bytes\":{bytes},\"count\":{n}}}"
        )),
        "{j}"
    );
}
