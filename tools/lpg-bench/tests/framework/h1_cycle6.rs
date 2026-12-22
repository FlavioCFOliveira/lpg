//! Cycle 6 fixes (rmp #307 to #310, #314, #315): profiled runs kept out of
//! history comparisons, the off-CPU share's thread time, heap-profiling
//! markers outside the counting allocator, unique results directories,
//! the process I/O labels and probe reads, and exact time limits.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use lpg_bench::Benchmark;
use lpg_bench::stats::Outcome;
use serde_json::Value;

use crate::support::{self, Log, Scratch, stats_of};

const P: &str = "print.props=false\nlog.step=0\n";

/// `lpg-bench run <alg>` with results in `results`, seed 1 and `envs`;
/// returns its stdout, after checking that it succeeded.
fn run_bin(alg: &Path, results: &Path, work: &Path, envs: &[(&str, &str)]) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_lpg-bench"));
    cmd.arg("run")
        .arg(alg)
        .env("LPG_BENCH_WORK_DIR", work)
        .env("LPG_BENCH_RESULTS_DIR", results)
        .env("LPG_BENCH_SEED", "1")
        .env_remove("LPG_BENCH_PROFILED")
        .env_remove("LPG_BENCH_RUN_ID");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("run lpg-bench");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
}

/// `lpg-bench history <args>` over the results directory `results`.
fn history(results: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_lpg-bench"))
        .arg("history")
        .args(args)
        .env("LPG_BENCH_RESULTS_DIR", results)
        .output()
        .expect("run lpg-bench history");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "{text}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    text
}

/// The results file a run printed, as lines.
fn results_of(stdout: &str) -> Vec<Value> {
    let p = stdout
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("results: "))
        .unwrap_or_else(|| panic!("no results line in\n{stdout}"));
    lpg_bench::results::read(Path::new(p.trim())).unwrap()
}

/// rmp #307: a run whose figures were taken under heaptrack, perf or
/// strace (the child of `--profile heap|cpu` or `--trace io`, which runs
/// with `LPG_BENCH_PROFILED`) is recorded as profiled, listed apart by
/// `history`, and never compared, by the trend or by `--check`, with an
/// unprofiled record or with another profiled one. Before, `history`
/// printed the heap-profiled record's +1006.8 % as a change (rmp #306
/// FINDING 2732).
#[test]
fn profiled_runs_are_marked_and_never_compared() {
    let results = Scratch::results("h1-prof");
    let work = Scratch::ram("h1-prof");
    let alg = results.path().join("prof.alg");
    std::fs::write(&alg, format!("{P}{{ \"S\" {{ Wait(0s) }} : 2 }} : 2\n")).unwrap();
    let r = results.path();
    run_bin(&alg, r, work.path(), &[]);
    for p in ["Cpu", "Heap", "Io"] {
        run_bin(&alg, r, work.path(), &[("LPG_BENCH_PROFILED", p)]);
    }
    run_bin(&alg, r, work.path(), &[]);
    let recs: Vec<Value> = std::fs::read_to_string(r.join("history.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let marks: Vec<Value> = recs.iter().map(|v| v["profiled"].clone()).collect();
    assert_eq!(
        marks,
        [
            Value::Null,
            "Cpu".into(),
            "Heap".into(),
            "Io".into(),
            Value::Null
        ],
        "the history records' marks"
    );
    let t = history(r, &["prof.alg"]);
    let (charted, apart) = t
        .split_once("profiled runs (not charted, not compared)")
        .unwrap_or_else(|| panic!("no profiled section in\n{t}"));
    assert!(charted.contains("history of prof.alg: 2 records"), "{t}");
    // Only the two unprofiled records are compared: one comparison per
    // task.
    let tasks = charted.matches("\n== ").count();
    assert!(tasks > 0, "{t}");
    assert_eq!(charted.matches("vs previous").count(), tasks, "{t}");
    assert!(!charted.contains("profiled:"), "{t}");
    for tool in ["perf record", "heaptrack", "strace"] {
        assert!(apart.contains(tool), "{tool} not listed apart in\n{t}");
    }
    assert!(!apart.contains("vs previous"), "{t}");
    // `--check`: the latest unprofiled record against the previous one.
    let c = history(r, &["--check", "prof.alg"]);
    let first = recs[0]["run_id"].as_str().unwrap();
    let last = recs[4]["run_id"].as_str().unwrap();
    assert!(
        c.contains(&format!("({last})")) && c.contains(&format!("({first})")),
        "{c}"
    );
    assert!(!c.contains("profiled:"), "{c}");
    // A profiled run as the newest record is named and not checked.
    run_bin(&alg, r, work.path(), &[("LPG_BENCH_PROFILED", "Heap")]);
    let c = history(r, &["--check", "prof.alg"]);
    assert!(
        c.starts_with("not checked: ") && c.contains("heaptrack"),
        "{c}"
    );
    assert!(
        c.contains("latest: ") && c.contains(&format!("({last})")),
        "{c}"
    );
    // The library check of the whole history agrees with the reduced read.
    let all = lpg_bench::history::load(r).unwrap();
    let few = lpg_bench::history::load_for_check(r, Some("prof.alg")).unwrap();
    assert_eq!(
        lpg_bench::history::check(&all, Some("prof.alg")),
        lpg_bench::history::check(&few, Some("prof.alg"))
    );
}

/// The UTC second stamps of the next `n` seconds.
fn next_stamps(n: u64) -> Vec<String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    (now..now + n).map(lpg_bench::results::utc_stamp).collect()
}

/// rmp #310: a run never writes into another run's results directory.
/// The directories of the same file and seed for the next 60 seconds
/// exist already (as when another run started in the same second): the
/// run takes a new one with a suffix and leaves them untouched; and two
/// runs started at once keep two directories and two complete results
/// files. Before, the second run of a second wrote into the first one's
/// directory and replaced its `results.jsonl` (rmp #306 FINDING 2733).
#[test]
fn each_run_gets_its_own_results_directory() {
    let results = Scratch::results("h1-dirs");
    let work = Scratch::ram("h1-dirs");
    let alg = results.path().join("dirs.alg");
    std::fs::write(&alg, format!("{P}{{ \"S\" {{ Wait(0s) }} : 2 }}\n")).unwrap();
    let seed = lpg_bench::seeds::format_seed(1);
    let taken: Vec<String> = next_stamps(60)
        .into_iter()
        .map(|s| format!("{s}-dirs-{seed}"))
        .collect();
    for t in &taken {
        let d = results.path().join(t);
        std::fs::create_dir(&d).unwrap();
        std::fs::write(d.join("results.jsonl"), "other run\n").unwrap();
    }
    let out = run_bin(&alg, results.path(), work.path(), &[]);
    let id = out
        .lines()
        .find_map(|l| l.strip_prefix("run id: "))
        .and_then(|l| l.split(';').next())
        .unwrap()
        .to_owned();
    assert!(
        taken.iter().any(|t| id == format!("{t}-2")),
        "{id} is not a suffixed id of a taken one"
    );
    for t in &taken {
        let text = std::fs::read_to_string(results.path().join(t).join("results.jsonl")).unwrap();
        assert_eq!(text, "other run\n", "{t} was written into");
    }
    let lines = results_of(&out);
    assert_eq!(lines.last().unwrap()["outcome"], "completed");
    assert_eq!(lines[0]["run_id"], id.as_str());
    // Two runs at once.
    let spawn = || {
        Command::new(env!("CARGO_BIN_EXE_lpg-bench"))
            .arg("run")
            .arg(&alg)
            .env("LPG_BENCH_WORK_DIR", work.path())
            .env("LPG_BENCH_RESULTS_DIR", results.path())
            .env("LPG_BENCH_SEED", "1")
            .env_remove("LPG_BENCH_RUN_ID")
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let (a, b) = (spawn(), spawn());
    let mut dirs = Vec::new();
    for c in [a, b] {
        let o = c.wait_with_output().unwrap();
        assert!(o.status.success());
        let text = String::from_utf8_lossy(&o.stdout).into_owned();
        let lines = results_of(&text);
        assert_eq!(lines.last().unwrap()["outcome"], "completed", "{text}");
        dirs.push(lines[0]["run_id"].as_str().unwrap().to_owned());
    }
    assert_ne!(dirs[0], dirs[1]);
    let hist = std::fs::read_to_string(results.path().join("history.jsonl")).unwrap();
    for d in &dirs {
        assert_eq!(
            hist.matches(&format!("\"run_id\":\"{d}\"")).count(),
            1,
            "{d}"
        );
    }
}

/// rmp #315: a time limit prints exactly: 50 µs as `50 us` (it printed
/// `0.000 s`, rmp #306 FINDING 2735), 1 500 ns as `1500 ns`, and a whole
/// number of milliseconds as before (`0.040 s`).
#[test]
fn time_limits_print_exactly() {
    let text =
        format!("{P}Sleep(timeout=0.00005s)\nSleep(timeout=0.0000015s)\nSleep(timeout=0.04s)\n");
    let (b, _, _) = support::run(&text, 1);
    let all = b.run_data().points().task_stats();
    let msg = |n: &str| match &all.iter().find(|s| s.name == n).unwrap().outcome {
        Outcome::TimedOut(m) => m.clone(),
        o => panic!("{n}: {o:?}"),
    };
    let m = msg("Sleep(timeout=0.00005s)");
    assert!(m.contains("reached the limit 50 us;"), "{m}");
    assert!(
        m.starts_with("elapsed ") && m.contains(" us reached"),
        "{m}"
    );
    let m = msg("Sleep(timeout=0.0000015s)");
    assert!(m.contains("reached the limit 1500 ns;"), "{m}");
    let m = msg("Sleep(timeout=0.04s)");
    assert!(m.contains("reached the limit 0.040 s;"), "{m}");
}

/// rmp #314: the process-wide `rchar` and `syscr` of a window hold the
/// probes' own reads, which the probes count and every window carries:
/// a serial sequence of 20 runs holds at least its children's probe
/// reads, no more than its `syscr` and `rchar`; the attribution's process
/// fact shows them, the report's legend and the `--trace io` table's
/// header say the figures are the whole process's.
#[test]
fn process_io_shows_the_probes_own_reads() {
    let (b, _, _) = support::run(&format!("{P}{{ \"S\" {{ Count }} : 20 }}\n"), 1);
    let s = &stats_of(&b, "S")[0];
    let io = s.resources.io.as_ref().unwrap();
    assert!(io.probe_reads >= 20, "{io:?}");
    assert!(
        io.probe_reads <= io.syscr && io.probe_rchar <= io.rchar,
        "{io:?}"
    );
    assert!(io.probe_rchar > 0, "{io:?}");
    let leaf = &stats_of(&b, "Count")[0];
    let lio = leaf.resources.io.as_ref().unwrap();
    // A leaf window holds its start reading of /proc/self/io only.
    assert_eq!(lio.probe_reads, 1, "{lio:?}");
    assert!(
        lio.probe_rchar > 0 && lio.probe_rchar <= lio.rchar,
        "{lio:?}"
    );
    let (text, _, _) = lpg_bench::attrib::section(b.run_data());
    assert!(
        text.contains("process (whole process, the framework's I/O included): rchar")
            && text.contains("reads are the framework probes' own"),
        "{text}"
    );
    let all = b.run_data().points().task_stats();
    let r = lpg_bench::report::compute(lpg_bench::report::Kind::SumByName, None, &all);
    let rep = lpg_bench::report::render(&r, b.run_data());
    assert!(rep.contains(lpg_bench::report::PROCESS_IO_NOTE), "{rep}");
    assert!(
        lpg_bench::profile::trace_header().contains("whole lpg-bench process")
            && lpg_bench::profile::trace_header().contains(lpg_bench::report::PROCESS_IO_NOTE)
    );
    // The results file carries them.
    let mut v = lpg_bench::results::stats_json(s);
    let io_json = v["resources"]["io"].take();
    assert_eq!(io_json["probe_reads"], io.probe_reads);
    assert_eq!(io_json["probe_rchar"], io.probe_rchar);
}

/// rmp #309: a heap-profiling marker is outside every counter of the
/// counting allocator: no allocation, no framework allocation, no peak;
/// in a run with heap markers (`LPG_BENCH_PROFILED=Heap`, as under
/// `--profile heap`), a sequence's figures do not hold its children's
/// 118 MiB markers (rmp #306 FINDING 2736: 123 MB peaks, 494 MB of
/// `fwkAlloc`). The allocation-site attribution totals the framework's
/// allocations apart.
#[test]
fn heap_markers_are_outside_every_counter() {
    let size = lpg_bench::ext::MARKER_BASE;
    let s = lpg_bench::probes::alloc::start();
    lpg_bench::probes::alloc::marker(size);
    let d = lpg_bench::probes::alloc::end(s).unwrap();
    assert_eq!((d.count, d.framework_count), (0, 0), "{d:?}");
    assert!(d.peak_bytes < 1 << 20, "{d:?}");
    let results = Scratch::results("h1-heap");
    let work = Scratch::ram("h1-heap");
    let alg = results.path().join("heap.alg");
    std::fs::write(
        &alg,
        format!("{P}{{ \"S\" {{ Wait(0s) }} : 3 }}\nRepSumByName\n"),
    )
    .unwrap();
    let out = run_bin(
        &alg,
        results.path(),
        work.path(),
        &[("LPG_BENCH_PROFILED", "Heap")],
    );
    let lines = results_of(&out);
    let seq = lines
        .iter()
        .find(|l| l["type"] == "task_stat" && l["name"] == "S")
        .unwrap_or_else(|| panic!("{out}"));
    let a = &seq["resources"]["alloc"];
    let fw = a["framework_bytes"].as_u64().unwrap();
    assert!(fw < 1 << 20, "framework bytes {fw}: {a}");
    if let Some(p) = a["peak_bytes"].as_u64() {
        assert!(p < 1 << 20, "peak {p}: {a}");
    }
    // rmp #309: the report labels the figures as heaptrack's process's.
    assert!(
        out.contains("PROFILED RUN: every figure was measured under heaptrack")
            && out.contains("not lpg's unprofiled peaks"),
        "{out}"
    );
    let plain = lpg_bench::report::profiled_note(None);
    assert!(plain.is_none());
    let cpu = lpg_bench::report::profiled_note(Some("Cpu")).unwrap();
    assert!(
        cpu.contains("perf record") && !cpu.contains("heap peaks"),
        "{cpu}"
    );
}

/// rmp #309: an allocation between the markers of a section in which
/// every thread counts aside (`framework_all`) is the framework's in the
/// site totals, whatever its stack (an lpg thread's stack holds no frame
/// of the framework), as the counting allocator counts it; outside such a
/// section the same stack is the task's. The markers are placed only in a
/// heap-profiled process. Before, `Scale`, `Seq` and `TxSize_4` totalled
/// 1.263, 1.155 and 1.127 times the counter's allocations (rmp #309
/// FINDING 2766), the excess equal to the counter's framework allocations
/// the stacks did not tell apart.
#[test]
fn aside_sections_are_the_framework_s_in_the_site_totals() {
    use lpg_bench::attrib::hot::attribute_heap;
    use lpg_bench::ext::{MARKER_ASIDE_END, MARKER_ASIDE_START};
    let base = 123_456_789usize;
    assert_eq!(
        (MARKER_ASIDE_START, MARKER_ASIDE_END),
        (
            lpg_bench::ext::MARKER_BASE - 2,
            lpg_bench::ext::MARKER_BASE - 1
        )
    );
    // Run 0's window; inside it an aside section holds one allocation of
    // lpg's stack; the same stack allocates again after the section.
    let text = format!(
        "v 10100 2\ns 9 lpg-bench\ns 2f _ZN3lpg7storage4pool4Pool5fetch17h0123456789abcdefE\n\
         s c __rust_alloc\ni 1000 1 2\ni 2000 1 3\nt 1 0\nt 2 1\n\
         a {:x} 1\na {:x} 1\na {:x} 1\na 40 2\na {:x} 1\n\
         + 0\n+ 1\n+ 3\n+ 2\n+ 3\n+ 4\n",
        base,
        base - 2,
        base - 1,
        base + 1
    );
    let names: std::collections::BTreeMap<u64, String> = [(0, "Task".to_owned())].into();
    let out = attribute_heap(&text, &names, base).unwrap();
    let t = &out["Task"];
    assert_eq!(t.framework, (1, 0x40), "{t:?}");
    assert_eq!((t.allocations, t.bytes), (1, 0x40), "{t:?}");
}

/// rmp #309: the framework frame rule and the separate framework total of
/// the heap attribution.
#[test]
fn heap_sites_total_the_framework_apart() {
    use lpg_bench::attrib::hot::{attribute_heap, framework_frame};
    for (f, want) in [
        ("lpg_bench::stats::Points::mark_end_with", Some(true)),
        ("<lpg_bench::spool::Spool>::write", Some(true)),
        ("<std::fs::File as lpg_bench::probes::X>::y", Some(true)),
        ("lpg_bench::exec::run_inner", Some(true)),
        ("lpg_bench::tasks::db::AddNodes::do_logic", Some(false)),
        ("lpg_bench::execx::f", Some(false)),
        ("lpg::storage::pool::Pool::fetch", Some(false)),
        ("std::vec::Vec<u8>::push", None),
    ] {
        assert_eq!(framework_frame(f), want, "{f}");
    }
    let base = 123_456_789u64;
    // Four allocations in the window of run 0, each through Rust's global
    // allocator (rmp #328): from lpg under the measured logic's caller;
    // from the framework's statistics, whose ip holds an lpg function
    // inlined into them (an `i` record names the innermost first, rmp
    // #328; the statistics' frame decides); from the feeds in a set-up
    // (lpg_bench code outside `do_logic`: the framework's); from the feeds
    // under `do_logic` (measured).
    let text = format!(
        "v 10100 2\ns 9 lpg-bench\ns c __rust_alloc\ns 2f _ZN3lpg7storage4pool4Pool5fetch17h0123456789abcdefE\n\
         s 4 main\ns 29 lpg_bench::stats::Points::mark_end_with\ns 3 f.rs\n\
         s 3c lpg_bench::feeds::element_maker::ElementMaker::next_batch_of\n\
         s 46 <lpg_bench::tasks::db::AddNodes as lpg_bench::task::PerfTask>::do_logic\n\
         i 1000 1 2\ni 2000 1 3\ni 3000 1 4\ni 4000 1 3 6 1 5 6 2\ni 5000 1 7\ni 6000 1 8\n\
         t 3 0\nt 2 1\nt 1 2\nt 4 1\nt 5 1\nt 6 1\nt 5 6\nt 1 4\nt 1 5\nt 1 7\n\
         a {:x} 1\na 40 3\na {:x} 1\na 20 8\na 10 9\na 8 a\n\
         + 0\n+ 1\n+ 3\n+ 4\n+ 5\n+ 2\n",
        base,
        base + 1
    );
    let names: std::collections::BTreeMap<u64, String> = [(0, "Task".to_owned())].into();
    let out = attribute_heap(&text, &names, base as usize).unwrap();
    let t = &out["Task"];
    assert_eq!(t.framework, (2, 48), "{t:?}");
    assert_eq!((t.allocations, t.bytes), (2, 72), "{t:?}");
    let sites: Vec<&str> = t.sites.keys().map(String::as_str).collect();
    assert_eq!(
        sites,
        [
            "lpg::storage::pool::Pool::fetch",
            "lpg_bench::feeds::element_maker::ElementMaker::next_batch_of"
        ]
    );
    assert!(lpg_bench::attrib::hot::logic_frame(
        "<lpg_bench::tasks::db::AddNodes as lpg_bench::task::PerfTask>::do_logic"
    ));
}

/// The off-CPU share of every row, or why it is unavailable.
fn shares(b: &Benchmark) -> Vec<(String, Result<f64, String>)> {
    let panels = lpg_bench::attrib::panels(b.run_data()).unwrap();
    panels
        .iter()
        .filter_map(|p| {
            let s = p.stats.as_ref()?;
            let c = s.resources.cpu.as_ref().ok()?;
            Some((
                p.name.clone(),
                lpg_bench::attrib::off_cpu_checked(c.user_us + c.sys_us, p.off_ns),
            ))
        })
        .collect()
}

/// rmp #308: on no-op parallel blocks of 1, 2 and 4 threads, nested
/// blocks and a background task, with no database (no thread but the
/// framework's and the idle tokio runtime), every row has an off-CPU
/// share, in [0, 1]: OFF / (CPU + OFF), CPU + OFF holding each thread's
/// start-up and exit. The runs shared with concurrent runs have none, with
/// the reason. Before, the clones counted from their spawn to their join,
/// which their CPU exceeded (a one-thread block's share was n/a), and
/// earlier from their first run to their last (shares about -288, rmp
/// #306 FINDING 2727).
#[test]
fn off_cpu_share_of_framework_threads_is_a_share() {
    let text = format!(
        "{P}{{ \"R\" [ \"W1\" Count ] : 1\n[ \"W2\" Count ] : 2\n[ \"W4\" Count ] : 4\n\
         [ \"O\" [ \"I\" Count ] : 2 ] : 2\n{{ \"K\" {{ \"C\" Count }} : * : 20000/sec & Wait(0.001s) }} }} : 20\n"
    );
    let (b, _, _) = support::run(&text, 1);
    let mut blocks = Vec::new();
    for (name, off) in shares(&b) {
        match off {
            Ok(off) => {
                assert!((0.0..=1.0).contains(&off), "{name}: {off}");
                blocks.push(name);
            }
            Err(e) => assert!(e.contains("shared with concurrent runs"), "{name}: {e}"),
        }
    }
    for name in ["W1_Par", "W2_2_Par", "W4_4_Par", "O_2_Par", "K", "R_20"] {
        assert!(
            blocks.iter().any(|n| n == name),
            "{name} has a share: {blocks:?}"
        );
    }
    let (t, _, _) = lpg_bench::attrib::section(b.run_data());
    assert!(!t.contains("above 100 %"), "{t}");
}

/// Spins until this thread has run `ns` of CPU (its own clock), so that
/// the work is the same whatever the load.
fn spin_cpu(ns: u64) {
    let end = lpg_bench::probes::thread_cpu_ns() + ns;
    let mut x = 0u64;
    while lpg_bench::probes::thread_cpu_ns() < end {
        x = std::hint::black_box(x.wrapping_add(1));
    }
}

/// rmp #308: a thread the framework did not start (as lpg's tokio worker
/// and background threads) that runs in a window is counted: one that
/// spins through a task's 20 ms sleep makes the window hold two threads,
/// so CPU + OFF is the two threads' time over it, to within the edges'
/// gaps (rmp #334), whatever the load;
/// the sleeping thread's 20 ms are off CPU. The rule on fixed figures. A
/// thread that is not the framework's and starts and ends inside a window
/// is seen by neither edge: the thread-creation probe (`probe.spawns`)
/// counts it, and its lifetime from the kernel's task records gives its
/// off-CPU time (rmp #323; before, the share was n/a).
#[test]
fn threads_the_framework_did_not_start_are_counted() {
    use lpg_bench::attrib::off_cpu_checked;
    assert_eq!(off_cpu_checked(250, 750_000), Ok(0.75));
    assert_eq!(off_cpu_checked(1_000, 0), Ok(0.0));
    assert!(off_cpu_checked(1_000, -1).is_err_and(|e| e.contains("inconsistent")));
    assert!(off_cpu_checked(0, 0).is_err());
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let s2 = Arc::clone(&stop);
    let spinner = std::thread::spawn(move || {
        while !s2.load(std::sync::atomic::Ordering::Relaxed) {
            spin_cpu(100_000);
        }
    });
    let (b, _, _) = support::run(&format!("{P}{{ \"S\" Wait(0.02s) }}\n"), 1);
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    spinner.join().unwrap();
    let s = &stats_of(&b, "S")[0];
    let o = s.resources.off_cpu.as_ref().unwrap();
    assert_eq!(o.others, 1, "the spinning thread ran in the window: {o:?}");
    assert!(o.own_ns >= 19_000_000, "{o:?}");
    let cpu = s.resources.cpu.as_ref().unwrap();
    let off = lpg_bench::attrib::run_off_ns(&s.resources).unwrap();
    // CPU + OFF is the two threads' time: the own thread's span between
    // its clock reads (the window and the probes around it, longer when
    // the thread is preempted there) and the window for the spinner
    // (`span_ns`, at least twice the window), less the CPU the spinner ran
    // in the gaps between its clock reads and the window's clocks, which
    // its off-CPU time leaves out and getrusage does not hold: at most
    // those gaps' wall time (`edge_ns`, rmp #334: 2.9 ms when the window's
    // thread was preempted after the end clock under 16 concurrent
    // processes, where the former check, twice the elapsed time within 2 %,
    // failed 3 of 640 runs; rmp #330 FINDING 2916). The former 2 % of the
    // two threads' time is kept for the rest (measured: 0 to 43 µs).
    let lives = (cpu.user_us + cpu.sys_us) * 1_000 + off;
    #[allow(clippy::cast_possible_wrap)]
    let (span, edge, slack) = (
        o.span_ns as i64,
        o.edge_ns as i64,
        (s.elapsed_ns / 25) as i64,
    );
    assert!(o.span_ns >= 2 * s.elapsed_ns, "{o:?}");
    assert!(
        lives <= span + slack && lives >= span - slack - edge,
        "CPU + OFF {lives} ns against {span} ns: {o:?}"
    );
    // Threads started and ended inside the task, with the creation probe.
    let log = Arc::new(Log::default());
    let mut reg = support::registry(&log);
    support::add(&mut reg, &log, "Foreign", |_, _| {
        std::thread::scope(|s| {
            for _ in 0..2 {
                s.spawn(|| spin_cpu(2_000_000));
            }
        });
        Ok(1)
    });
    // A run whose edge reads were preempted (their summed gaps 1 ms or
    // more: 1.59 ms seen once in the whole suite, rmp #346) cannot tell a
    // wrong span from the gaps' allowance below: measured again, whatever
    // its other figures are.
    let measure = || {
        let mut b = Benchmark::from_text(
            &format!("{P}probe.spawns=true\nForeign\n"),
            &[],
            &reg,
            support::opts(1),
        )
        .unwrap();
        b.execute().unwrap();
        b
    };
    let preempted = |b: &Benchmark| {
        let o = &stats_of(b, "Foreign")[0].resources.off_cpu;
        o.as_ref().is_ok_and(|o| o.edge_ns >= 1_000_000)
    };
    let mut b = measure();
    for _ in 0..20 {
        if !preempted(&b) {
            break;
        }
        b = measure();
    }
    let f = &stats_of(&b, "Foreign")[0];
    match &f.resources.spawns {
        Ok(n) => {
            assert_eq!(*n, 2);
            // A thread joined just before the window's end may still be
            // listed at the end edge: it is then counted from its
            // creation (the probe's time); the others are timed from the
            // kernel's FORK and EXIT records (rmp #323), so CPU + OFF is
            // the seen threads' time plus the unseen threads' lifetimes,
            // to within the CPU in µs (1 µs) and, below, the CPU that
            // threads counted from a clock read ran after the window's
            // CPU reading and before their read: their off-CPU time
            // leaves it out and getrusage does not hold it. A thread
            // runs at most the wall time of that gap, so it is at most
            // the edges' gaps (`edge_ns`, rmp #334: an exiting scoped
            // thread missed by 3-38 µs under 16 concurrent processes,
            // rmp #330 FINDING 2916). A wrong span or lifetime (2 ms a
            // thread) exceeds that bound.
            let o = f.resources.off_cpu.as_ref().unwrap();
            assert_eq!(o.born + o.unseen, 2, "{o:?}");
            assert!(o.edge_ns < 1_000_000, "{o:?}");
            let off = lpg_bench::attrib::run_off_ns(&f.resources).unwrap();
            let cpu = f.resources.cpu.as_ref().unwrap();
            let lives = (cpu.user_us + cpu.sys_us) * 1_000 + off;
            #[allow(clippy::cast_possible_wrap)]
            let want = (o.span_ns + o.unseen_ns) as i64;
            #[allow(clippy::cast_possible_wrap)]
            let edge = o.edge_ns as i64;
            assert!(
                lives < want + 1_000 && lives > want - 1_000 - edge,
                "{lives} vs {want}: {o:?}"
            );
            // Each unseen thread spun 2 ms: its lifetime holds it.
            assert!(o.unseen_ns >= o.unseen * 2_000_000, "{o:?}");
            let (t, j, _) = lpg_bench::attrib::section(b.run_data());
            let task = j["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|x| x["task"] == "Foreign")
                .unwrap();
            assert!(task["off_cpu_share"].is_number(), "{t}");
        }
        // Unprivileged perf events refused above paranoid level 2.
        Err(e) => eprintln!("thread creations unavailable: {e}"),
    }
}

/// The framework work of every run named `name`.
fn fw_of(b: &Benchmark, name: &str) -> Vec<lpg_bench::probes::FrameworkWork> {
    stats_of(b, name)
        .iter()
        .map(|s| *s.resources.framework.as_ref().unwrap())
        .collect()
}

/// rmp #311, #312: the exits of framework threads joined in a section of
/// the joining thread's clock are disclosed per row: one per background
/// task, one per clone of a parallel block started by a clone; none for a
/// parallel block of the main thread, whose joining section reads the
/// process's clock from the last clone's end. Each is bracketed by
/// readings of the process's clock and has an upper bound (rmp #346):
/// the background tasks run until stopped, so their last readings fall in
/// the joining thread's stopping section. The report row shows the note.
#[test]
fn exits_out_of_every_section_are_disclosed() {
    let text = format!(
        "{P}{{ \"K\" {{ \"C\" Count }} : * : 20000/sec & Wait(0.0005s) }} : 5\n\
         [ \"O\" [ \"I\" Count ] : 2 ] : 2\n[ \"T\" Count ] : 2\nRepSumByName\n"
    );
    let (b, _, _) = support::run(&text, 1);
    // Each row must exist, so that no check below passes vacuously.
    let rows = |name: &str| {
        let fs = fw_of(&b, name);
        assert!(!fs.is_empty(), "no run of {name}");
        fs
    };
    for f in rows("K_5") {
        assert_eq!(
            f.thread_exits, 5,
            "one per background task, five repetitions: {f:?}"
        );
        assert_eq!(f.thread_exits_bounded, 5, "{f:?}");
        assert!(f.thread_exit_bound_ns > 0, "{f:?}");
    }
    for f in rows("O_2_Par") {
        assert_eq!(f.thread_exits, 4, "two inner blocks of two clones: {f:?}");
        assert_eq!(f.thread_exits_bounded, 4, "{f:?}");
        assert!(f.thread_exit_bound_ns > 0, "{f:?}");
    }
    for f in rows("I_2_Par") {
        assert_eq!(f.thread_exits, 2, "{f:?}");
        assert_eq!(f.thread_exits_bounded, 2, "{f:?}");
    }
    for f in rows("T_2_Par") {
        assert_eq!(f.thread_exits, 0, "{f:?}");
    }
    let all = b.run_data().points().task_stats();
    let r = lpg_bench::report::compute(lpg_bench::report::Kind::SumByName, None, &all);
    let rep = lpg_bench::report::render(&r, b.run_data());
    let row = rep
        .lines()
        .find(|l| l.starts_with("O_2_Par "))
        .unwrap_or_else(|| panic!("{rep}"));
    assert!(row.contains("thread exits ≤"), "{row}");
    assert!(
        rep.contains("in no section: N thread exits ≤ X µs (upper bound)"),
        "{rep}"
    );
}

/// rmp #313: a rate-paced parallel block of the main thread starts its
/// spawning section at the block window's start reading, on the process's
/// clock, and switches to the spawning thread's clock at its first spawn:
/// one more disclosed edge than before (2 per clone, the switch, the
/// joining section's start), and the CPU before the first spawn, 4.6 µs
/// per block before (rmp #313 TEST), is in a section.
#[test]
fn paced_block_spawning_starts_at_the_window() {
    let (b, _, _) = support::run(
        &format!("{P}{{ \"S\" [ \"P\" Count ] : 2 : 2000/sec }} : 20\n"),
        1,
    );
    for f in fw_of(&b, "P_2_2000/sec_Par") {
        // The last clone's edge is missing when the spawning thread
        // releases the clones (rmp #304 test).
        assert!((5..=6).contains(&f.clock_edges), "{f:?}");
    }
    let edges: u64 = fw_of(&b, "P_2_2000/sec_Par")
        .iter()
        .map(|f| f.clock_edges)
        .sum();
    assert!(edges > 20 * 5, "the switch edge is counted: {edges}");
}
