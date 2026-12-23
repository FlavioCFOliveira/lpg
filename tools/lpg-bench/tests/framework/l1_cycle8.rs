//! Batch L (rmp #322 to #327): the heap profile's innermost-frame owner
//! rule, the off-CPU share's unseen threads, like-with-like history and
//! comparison directories, the retry back-off sleep, the hardware
//! counters' residual, and the display fixes of the I/O and latency lines.

use std::collections::BTreeMap;

use lpg_bench::attrib::{mean_text, run_off_ns};
use lpg_bench::history::{self, Record};
use lpg_bench::probes::offcpu::OffCpu;
use lpg_bench::probes::rusage::Rusage;
use lpg_bench::probes::{FrameworkWork, Resources};
use serde_json::{Value, json};

use crate::support::{self, Scratch};

/// rmp #322: the innermost frame that is a task's `do_logic` or of a
/// framework module decides an allocation's owner, not a logic frame
/// anywhere on the stack. A clone running a sequence has its parent's
/// `exec::logic` on the stack of every child's set-up (rmp #321 FINDING
/// 2839: `ElementMaker::next_batch_of` and `BatchWrite::statements` of
/// `AddNodes`' set-up counted as the task's, 1.06-1.22x the counting
/// allocator's allocations).
#[test]
fn the_innermost_owner_frame_decides_a_heap_allocation() {
    use lpg_bench::attrib::hot::{attribute_heap, framework_stack};
    const NEXT: &str = "lpg_bench::feeds::element_maker::ElementMaker::next_batch_of";
    const SETUP: &str = "<lpg_bench::tasks::db::AddNodes as lpg_bench::task::PerfTask>::setup";
    const LOGIC: &str = "<lpg_bench::tasks::db::AddNodes as lpg_bench::task::PerfTask>::do_logic";
    const RUN: &str = "lpg::session::Session::run";
    for (frames, framework) in [
        // A child's set-up in a clone that runs a sequence.
        (
            vec![
                NEXT,
                SETUP,
                "lpg_bench::exec::setup",
                "lpg_bench::exec::run_inner",
                "lpg_bench::exec::run_serial",
                "lpg_bench::exec::logic",
                "lpg_bench::exec::run_inner",
            ],
            true,
        ),
        // The same feed under the child's measured logic.
        (
            vec![
                NEXT,
                LOGIC,
                "lpg_bench::exec::logic",
                "lpg_bench::exec::run_inner",
                "lpg_bench::exec::logic",
            ],
            false,
        ),
        // lpg under the executor's call, `do_logic` inlined away.
        (vec![RUN, "lpg_bench::exec::logic"], false),
        // The executor's own allocation in `exec::logic`.
        (
            vec!["alloc::vec::Vec<u8>::push", "lpg_bench::exec::logic"],
            true,
        ),
        // The statistics inside a measured logic's call: the framework's.
        (vec!["lpg_bench::stats::Points::mark", LOGIC], true),
        // A thread the framework started, without a logic or framework
        // frame: lpg_bench code, the framework's.
        (vec![NEXT, "std::thread::spawn"], true),
        // lpg's own thread: measured.
        (vec![RUN, "std::thread::spawn"], false),
    ] {
        assert_eq!(framework_stack(frames.clone()), framework, "{frames:?}");
    }
    // The same rule over a heaptrack recording: run 0's window holds the
    // set-up allocation (0x10), the logic's (0x20), the executor's own
    // (0x40) and lpg's under an inlined do_logic (0x80), each made through
    // Rust's global allocator (rmp #328: a stack without it is totalled
    // apart).
    let base = 123_456_789u64;
    let text = format!(
        "v 10100 2\ns 9 lpg-bench\ns 1 {NEXT}\ns 1 {SETUP}\ns 1 lpg_bench::exec::setup\n\
         s 1 lpg_bench::exec::run_inner\ns 1 lpg_bench::exec::logic\ns 1 {LOGIC}\ns 1 {RUN}\n\
         s 1 __rust_alloc\n\
         i 1000 1 2\ni 2000 1 3\ni 3000 1 4\ni 4000 1 5\ni 5000 1 6\ni 6000 1 7\ni 7000 1 8\n\
         i 8000 1 9\n\
         t 5 0\nt 4 1\nt 3 2\nt 2 3\nt 1 4\n\
         t 4 1\nt 5 6\nt 6 7\nt 1 8\nt 7 7\n\
         t 8 5\nt 8 9\nt 8 7\nt 8 a\n\
         a {:x} 1\na 10 b\na 20 c\na 40 d\na 80 e\na {:x} 1\n\
         + 0\n+ 1\n+ 2\n+ 3\n+ 4\n+ 5\n",
        base,
        base + 1
    );
    let names: BTreeMap<u64, String> = [(0, "Task".to_owned())].into();
    let out = attribute_heap(&text, &names, base as usize).unwrap();
    let t = &out["Task"];
    assert_eq!(t.framework, (2, 0x50), "{t:?}");
    assert_eq!((t.allocations, t.bytes), (2, 0xa0), "{t:?}");
}

fn resources(cpu_us: i64, off: OffCpu, spawns: Result<u64, String>) -> Resources {
    Resources {
        cpu: Ok(Rusage {
            user_us: cpu_us,
            ..Rusage::default()
        }),
        framework: Ok(FrameworkWork::default()),
        off_cpu: Ok(off),
        spawns,
        ..Resources::default()
    }
}

/// rmp #323: a window whose process CPU exceeds the summed time of the
/// threads seen has unseen threads: n/a with that reason without the
/// thread-creation probe (rmp #321 FINDING 2840: 0.004 printed where the
/// kernel gave 0.744); with it, their lifetimes from the kernel's `FORK`
/// and `EXIT` records and their CPU (the process's less the seen
/// threads') give their off-CPU time.
#[test]
fn unseen_threads_are_timed_or_make_the_share_unavailable() {
    // The E2 window: 309.4 ms of the own thread, 1 ms of it off CPU;
    // 332.7 ms of process CPU.
    let seen = OffCpu {
        own_ns: 1_000_000,
        span_ns: 309_400_000,
        ..OffCpu::default()
    };
    let e = run_off_ns(&resources(332_700, seen, Err("off".into()))).unwrap_err();
    assert!(e.contains("exceeds the summed time"), "{e}");
    assert!(e.contains("probe.spawns=true"), "{e}");
    // With the probe: eight unseen threads lived 1 000 ms together; their
    // CPU is 332.7 − 308.4 = 24.3 ms, so they were off CPU 975.7 ms.
    let timed = OffCpu {
        unseen: 8,
        unseen_ns: 1_000_000_000,
        ..seen
    };
    let off = run_off_ns(&resources(332_700, timed, Ok(8))).unwrap();
    assert_eq!(off, 1_000_000 + 1_000_000_000 - 24_300_000);
    let share = lpg_bench::attrib::off_cpu_checked(332_700, off).unwrap();
    assert!((share - 0.7459).abs() < 1e-3, "{share}");
    // A creation without its lifetime: n/a, as before.
    let short = OffCpu { unseen: 7, ..timed };
    let e = run_off_ns(&resources(332_700, short, Ok(8))).unwrap_err();
    assert!(e.contains("8 threads started and ended"), "{e}");
    // A window whose CPU fits its seen threads, within the readings'
    // resolution (2 µs of getrusage truncation).
    let fits = OffCpu {
        own_ns: 500,
        span_ns: 1_000_000,
        ..OffCpu::default()
    };
    assert_eq!(
        run_off_ns(&resources(1_001, fits, Err("off".into()))),
        Ok(500)
    );
    assert!(run_off_ns(&resources(1_003, fits, Err("off".into()))).is_err());
}

fn record(commit: &str, sha: Option<&str>, cpus: &str, mean: f64) -> Record {
    let mut v = json!({
        "type": "history", "kind": "run", "stat": history::STAT_RUNS, "run_id": commit,
        "date": "2026-12-22T00:00:00Z", "commit": commit, "alg": "x", "alg_path": "x.alg",
        "alg_hash": "h", "properties": {},
        "env_key": history::env_key(&json!({ "cpu_model": "C", "cpus_allowed": { "count": 1, "list": cpus } })),
        "warnings": [], "outcome": "completed",
        "tasks": { "T": { "failed": 0, "metrics": {
            "time_ns": { "mean": mean, "sd": 1.0, "n": 10, "cv_pct": null } } } },
    });
    if let Some(s) = sha {
        v["binary_sha256"] = json!(s);
    }
    Record::from_json(&v).unwrap()
}

/// rmp #324: `history` marks a comparison of two builds of one commit
/// (rmp #321 FINDING 2843: +14 % on `CreateDatabase` from code layout
/// alone) and of a record without its binary; a run on another allowed
/// CPU set is another environment, never charted with the first.
#[test]
fn history_marks_cross_build_pairs_and_splits_cpu_sets() {
    let a = "a".repeat(64);
    let b = "b".repeat(64);
    let recs = vec![
        record("c0ffee", Some(&a), "0-7", 100.0),
        record("c0ffee", Some(&b), "0-7", 114.0),
    ];
    let t = history::trend(&recs, "x", None, lpg_bench::competition::Metric::Time);
    let text = history::trend_text(&t, "x", &[]);
    assert!(text.contains("[cross-build: commit c0ffee"), "{text}");
    let c = history::check(&recs, Some("x"));
    assert!(c.contains("CONDITION: cross-build"), "{c}");
    // One binary: no mark; a binary not recorded: marked.
    let same = vec![
        record("c0ffee", Some(&a), "0-7", 100.0),
        record("c0ffee", Some(&a), "0-7", 101.0),
    ];
    assert!(!history::check(&same, Some("x")).contains("CONDITION: cross"));
    let unknown = vec![
        record("c0ffee", None, "0-7", 100.0),
        record("c0ffee", Some(&a), "0-7", 101.0),
    ];
    assert!(history::check(&unknown, Some("x")).contains("build unknown"));
    // Another CPU set: listed apart, not compared.
    let sets = vec![
        record("c0ffee", Some(&a), "0", 100.0),
        record("c0ffee", Some(&a), "0-7", 125.0),
    ];
    let t = history::trend(&sets, "x", None, lpg_bench::competition::Metric::Time);
    assert_eq!((t.records.len(), t.apart.len()), (1, 1));
    let c = history::check(&sets, Some("x"));
    assert!(c.contains("nothing to compare"), "{c}");
}

/// rmp #324: ids claimed in the same second are distinct in every root
/// (rmp #321 FINDING 2847: two comparisons shared one results, work and
/// scratch directory and deleted each other's database); an id taken in
/// one root only is skipped in all, and its directory in the others is
/// not left behind.
#[test]
fn ids_are_claimed_exclusively_in_every_root() {
    let s = Scratch::results("claim");
    let (r, w) = (s.path().join("results"), s.path().join("work"));
    std::fs::create_dir_all(w.join("base-2")).unwrap();
    let ids: Vec<String> = (0..5)
        .map(|_| lpg_bench::results::claim_dirs(&[&r, &w], "base").unwrap())
        .collect();
    assert_eq!(ids, ["base", "base-3", "base-4", "base-5", "base-6"]);
    assert!(!r.join("base-2").exists());
    for id in &ids {
        assert!(r.join(id).is_dir() && w.join(id).is_dir(), "{id}");
    }
}

/// rmp #324: every run's history record holds the SHA-256 of its binary,
/// hashed once and kept by the binary's identity; the environment holds
/// the allowed CPU set, as `sched_getaffinity` gives it.
#[test]
fn run_records_hold_the_binary_and_the_cpu_set() {
    let work = Scratch::ram("l1-bin");
    let text = "print.props=false\nlog.step=0\n{ \"W\" Wait(0s) } : 3\n";
    let r = support::bin("binsha", text, work.path(), &[], &[]);
    assert!(r.ok, "{}", r.all());
    let h = std::fs::read_to_string(r.results.path().join(history::FILE)).unwrap();
    let rec: Value = serde_json::from_str(h.lines().next().unwrap()).unwrap();
    let exe = env!("CARGO_BIN_EXE_lpg-bench");
    let out = std::process::Command::new("sha256sum")
        .arg(exe)
        .output()
        .unwrap();
    let want = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_owned();
    assert_eq!(rec["binary_sha256"], json!(want), "{rec}");
    let kept = std::fs::read_dir(r.results.path().join(history::BINARY_SUMS_DIR))
        .unwrap()
        .count();
    assert_eq!(kept, 1);
    let allowed = rustix::thread::sched_getaffinity(None).unwrap();
    assert_eq!(
        rec["fingerprint"]["cpus_allowed"]["count"],
        json!(allowed.count()),
        "{rec}"
    );
    assert!(r.stdout.contains("cpus_allowed = "), "{}", r.all());
}

/// The per-run task figures of `name` printed in the attribution section.
fn task_figures(stdout: &str, name: &str) -> BTreeMap<String, f64> {
    let mut lines = stdout
        .lines()
        .skip_while(|l| l.trim() != format!("{name}:"));
    lines
        .find_map(|l| l.trim().strip_prefix("task figures per run ("))
        .and_then(|l| l.split_once("): "))
        .map(|(_, f)| {
            f.split(", ")
                .filter_map(|kv| kv.split_once(' '))
                .filter_map(|(k, v)| Some((k.to_owned(), v.parse().ok()?)))
                .collect()
        })
        .unwrap_or_default()
}

/// rmp #325: the writers' retry back-off sleep is measured per run and
/// printed beside the elapsed time, never subtracted: no retry, no sleep;
/// each retry sleeps at least 1.6 ms (2 ms − 20 %).
#[test]
fn retry_back_off_sleep_is_shown_beside_elapsed() {
    let work = Scratch::ram("l1-retry");
    let text = "print.props=false\nlog.step=0\ngraph.source=synthetic\nsynthetic.nodes=40\n\
        synthetic.edges=0\nsynthetic.types=1\nsynthetic.skew=0\nbatch.size=40\nsource.forever=true\n\
        memory.cap=64M\ntx.size=40\nResetSystemErase\nCreateDatabase\nAddNodes\n\
        { \"UP\" [ \"U\" UpdateProps ] : 4 } : 3\nCloseDatabase\nRepSumByName\n";
    let r = support::bin("retry", text, work.path(), &[], &[]);
    assert!(r.ok, "{}", r.all());
    let f = task_figures(&r.stdout, "UpdateProps");
    let (retries, slept) = (f["retries"], f[lpg_bench::tasks::ingest::RETRY_SLEEP_MS]);
    if retries == 0.0 {
        assert!(slept == 0.0, "{f:?}");
    } else {
        assert!(slept >= retries * 1.6, "{f:?}");
    }
    assert!(
        r.stdout
            .contains("ms retry back-off sleep: lpg-bench's retry policy"),
        "{}",
        r.all()
    );
}

/// rmp #326: the hardware counters' residual on empty intervals is
/// calibrated and printed beside the counters, or n/a with its reason.
#[test]
fn hardware_counter_residual_is_disclosed() {
    let work = Scratch::ram("l1-hw");
    let text = "print.props=false\nlog.step=0\n{ \"W\" Wait(0s) } : 3\nRepSumByName\n";
    let r = support::bin(
        "hwres",
        text,
        work.path(),
        &["--set", "perf.counters=true"],
        &[],
    );
    assert!(r.ok, "{}", r.all());
    let cal = r.lines.iter().find(|l| l["type"] == "run").unwrap()["calibration"]["residual"]["hw"]
        .clone();
    match cal.get("instructions") {
        Some(i) => {
            assert!(i.as_u64().unwrap() > 0, "{cal}");
            assert!(
                r.stdout
                    .contains(&format!("hardware counters {i} instructions")),
                "{}",
                r.all()
            );
            assert!(
                r.stdout.contains("a task's own execution")
                    && r.stdout.contains("cause not established"),
                "{}",
                r.all()
            );
        }
        None => assert!(cal["unavailable"].is_string(), "{cal}"),
    }
}

/// rmp #327: means of counts with the precision they need, one precision
/// for every figure of a latency line (no percentile above the printed
/// maximum), the `--trace io` label, and the spool reads named.
#[test]
fn display_precision_and_labels() {
    for (v, want) in [
        (0.0, "0"),
        (2048.0, "2048"),
        (0.25, "0.25"),
        (0.05, "0.05"),
        (1.126, "1.13"),
        (12.34, "12.3"),
        (410.4, "410.4"),
        (0.000_25, "0.00025"),
    ] {
        assert_eq!(mean_text(v), want, "{v}");
    }
    let note = lpg_bench::report::profiled_note(Some("Io")).unwrap();
    assert!(
        note.contains("(--trace io)") && !note.contains("--profile io"),
        "{note}"
    );
    assert!(lpg_bench::report::PROCESS_IO_NOTE.contains("its reads of the record spool"));
    let work = Scratch::ram("l1-lat");
    let text = "print.props=false\nlog.step=0\n{ \"W\" Wait(0s) } : 40\nRepSumByName\n";
    let r = support::bin("lat", text, work.path(), &[], &[]);
    assert!(r.ok, "{}", r.all());
    let mut seen = 0;
    for l in r.stdout.lines().filter(|l| l.contains("time [µs]: n=")) {
        let v: BTreeMap<&str, f64> = l
            .split_whitespace()
            .filter_map(|kv| kv.split_once('='))
            .filter_map(|(k, v)| Some((k, v.parse().ok()?)))
            .collect();
        for p in ["p50", "p90", "p99", "p99.9"] {
            assert!(v[p] <= v["max"], "{l}");
        }
        seen += 1;
    }
    assert!(seen > 0, "{}", r.all());
}
