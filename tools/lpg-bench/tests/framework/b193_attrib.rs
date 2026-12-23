//! rmp #193: on-CPU versus off-CPU, a planted serial section's Karp–Flatt
//! fraction, a planted O(n²) growth exponent over named sequences (also
//! rmp #207 item 3), the formulas, the opportunity list, and the CPU and
//! heap profiles (also rmp #117).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use lpg_bench::Benchmark;
use lpg_bench::task::{PerfTask, Registry, TaskCtx, TaskError, TaskSpec};
use serde_json::Value;

use crate::support::{self, Log, Scratch, add, bin};

fn spin(ns: u64) {
    let end = lpg_bench::probes::mono_ns() + ns;
    let mut x = 0u64;
    while lpg_bench::probes::mono_ns() < end {
        x = std::hint::black_box(x.wrapping_add(1));
    }
}

#[derive(Clone)]
struct Param {
    n: u64,
    f: fn(u64, &TaskCtx<'_>),
}

impl PerfTask for Param {
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        (self.f)(self.n, ctx);
        Ok(1)
    }
    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

/// `Quad(n)`: n² × 500 ns of CPU (5 ms at n = 100, 320 ms at n = 800:
/// long enough that scheduling delays stay small against each run). `Planted(share%)`: a 200 ms job whose
/// `share` % is serial and whose rest is split over `concurrency` threads.
fn registry(log: &Arc<Log>) -> Registry {
    let mut r = support::registry(log);
    r.register("Quad", |s: &TaskSpec| {
        let n = s
            .params
            .as_deref()
            .ok_or("Quad(n)")?
            .trim()
            .parse()
            .map_err(|e| format!("{e}"))?;
        Ok(Box::new(Param {
            n,
            f: |n, _| spin(n * n * 500),
        }) as Box<dyn PerfTask>)
    });
    r.register("Planted", |s: &TaskSpec| {
        let n = s
            .params
            .as_deref()
            .ok_or("Planted(share%)")?
            .trim()
            .parse()
            .map_err(|e| format!("{e}"))?;
        Ok(Box::new(Param {
            n,
            f: |share, ctx| {
                let p: u64 = ctx.run.config().get("concurrency", 1).unwrap();
                let total = 200_000_000u64;
                spin(total * share / 100);
                let par = total * (100 - share) / 100 / p;
                std::thread::scope(|s| {
                    for _ in 0..p {
                        s.spawn(|| spin(par));
                    }
                });
            },
        }) as Box<dyn PerfTask>)
    });
    // `Sized(share%)`: as `Planted`, with a job of `work.ms` milliseconds
    // (a by-round property) instead of 200 ms.
    r.register("Sized", |s: &TaskSpec| {
        let n = s
            .params
            .as_deref()
            .ok_or("Sized(share%)")?
            .trim()
            .parse()
            .map_err(|e| format!("{e}"))?;
        Ok(Box::new(Param {
            n,
            f: |share, ctx| {
                let p: u64 = ctx.run.config().get("concurrency", 1).unwrap();
                let total = ctx.run.config().get("work.ms", 100u64).unwrap() * 1_000_000;
                spin(total * share / 100);
                let par = total * (100 - share) / 100 / p;
                std::thread::scope(|s| {
                    for _ in 0..p {
                        s.spawn(|| spin(par));
                    }
                });
            },
        }) as Box<dyn PerfTask>)
    });
    add(&mut r, log, "LockWait", |_, _| {
        let m = Arc::new(Mutex::new(0u64));
        let g = m.lock().unwrap();
        let m2 = Arc::clone(&m);
        let h = std::thread::spawn(move || *m2.lock().unwrap() += 1);
        std::thread::sleep(Duration::from_millis(50));
        drop(g);
        h.join().unwrap();
        Ok(1)
    });
    r
}

fn attribution(text: &str) -> (Benchmark, String, Value) {
    let log = Arc::new(Log::default());
    let mut b = Benchmark::from_text(text, &[], &registry(&log), support::opts(1)).unwrap();
    b.execute().unwrap();
    let (t, j, _) = lpg_bench::attrib::section(b.run_data());
    (b, t, j)
}

fn task<'a>(j: &'a Value, name: &str) -> &'a Value {
    j["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task"] == name)
        .unwrap_or_else(|| panic!("{name} not in {j}"))
}

#[test]
fn cpu_bound_versus_sleeping_and_lock_waiting() {
    let (_, text, j) = attribution("print.props=false\nlog.step=0\nBusy\nSleep\nLockWait\n");
    let busy = task(&j, "Busy");
    let cores = busy["cores_used"].as_f64().unwrap();
    let off = busy["off_cpu_share"].as_f64().unwrap();
    assert!((0.8..=1.2).contains(&cores), "cores used {cores}\n{text}");
    assert!(off.abs() < 0.2, "off-CPU {off}\n{text}");
    for name in ["Sleep", "LockWait"] {
        let t = task(&j, name);
        let off = t["off_cpu_share"].as_f64().unwrap();
        assert!(off > 0.9, "{name}: off-CPU {off}\n{text}");
        assert!(t["vcsw"].as_i64().unwrap() > 0, "{name}: {t}");
    }
    assert!(
        text.contains("cores used = CPU / elapsed")
            && text.contains("Karp–Flatt e = (1/S − 1/p) / (1 − 1/p)")
    );
}

#[test]
fn pure_formulas() {
    use lpg_bench::attrib::{cores_used, fit_loglog, karp_flatt, off_cpu_share, speedup};
    assert_eq!(cores_used(500_000, 1_000_000_000), Some(0.5));
    // rmp #308: OFF / (CPU + OFF), 250 ms of CPU and 750 ms off CPU.
    assert_eq!(off_cpu_share(250_000, 750_000_000), Some(0.75));
    assert_eq!(speedup(8.0, 2.0), Some(4.0));
    // e = (1/S - 1/p) / (1 - 1/p): S = 4 on 8 → (0.25 - 0.125) / 0.875.
    assert!((karp_flatt(4.0, 8.0).unwrap() - 0.125 / 0.875).abs() < 1e-12);
    assert_eq!(karp_flatt(1.0, 1.0), None);
    let f = fit_loglog(&[(1.0, 3.0), (2.0, 12.0), (4.0, 48.0)]).unwrap();
    assert!((f.slope - 2.0).abs() < 1e-12 && f.se.unwrap() < 1e-9 && f.n == 3);
    assert!(fit_loglog(&[(1.0, 1.0)]).is_none());
}

/// Process CPU above elapsed × hardware threads is impossible: the CPU
/// shares are unavailable, never printed as cores used. The figures are
/// the quick tier's `CloseSession` (long-run step 2): 14 runs of 16 µs in
/// all against 384 µs of process CPU on 16 threads, printed as "cores
/// used 23.80" before the fix.
#[test]
fn cpu_above_elapsed_times_threads_is_unavailable() {
    use lpg_bench::attrib::cpu_resolved;
    let e = cpu_resolved(384, 16_134, Some(16)).unwrap_err();
    assert!(
        e.contains("384 µs") && e.contains("16 hardware threads"),
        "{e}"
    );
    assert!(e.contains("{ X > : N"), "{e}");
    // The bound itself is possible: 16 cores for the whole interval.
    assert_eq!(cpu_resolved(16, 1_000, Some(16)), Ok(()));
    assert!(cpu_resolved(17, 1_000, Some(16)).is_err());
    // Unknown thread count or no CPU: the figure stays as computed.
    assert_eq!(cpu_resolved(384, 16_134, None), Ok(()));
    assert_eq!(cpu_resolved(0, 0, Some(16)), Ok(()));
}

/// A run shorter than 100 × the process CPU of an empty interval has no
/// CPU shares (long-run step 3: the quick tier's `SetProp`, about 1 µs,
/// printed "on-CPU 1272 % … lpg's own threads ran in parallel (cores used
/// 12.72)", below the 16-thread bound of [`cpu_resolved`]).
#[test]
fn cpu_residual_floor_formula() {
    use lpg_bench::attrib::cpu_above_floor;
    // 14 µs residual → a 1.4 ms floor on the mean run.
    let e = cpu_above_floor(50 * 100_000, 50, Some(14)).unwrap_err();
    assert!(e.contains("100 ×") && e.contains("14 µs"), "{e}");
    assert!(e.contains("{ X > : N"), "{e}");
    assert_eq!(cpu_above_floor(50 * 1_400_000, 50, Some(14)), Ok(()));
    assert_eq!(cpu_above_floor(1_000, 1, None), Ok(()));
    assert_eq!(cpu_above_floor(1_000, 1, Some(0)), Ok(()));
}

/// In a run: 98 µs of CPU per run (`Quad(14)`), inside the thread bound
/// of [`lpg_bench::attrib::cpu_resolved`] but below the residual floor.
#[test]
fn runs_below_the_cpu_residual_floor_have_no_cpu_shares() {
    let (b, _, j) = attribution("print.props=false\nlog.step=0\n{ \"Short\" Quad(14) } : 50\n");
    let residual = b.run_data().calibration().residual_cpu_us;
    let t = task(&j, "Quad(14)");
    assert!(
        residual > 0,
        "the calibrated CPU residual is {residual} µs: the floor is not exercised"
    );
    assert!(
        residual * 100 > 98,
        "residual {residual} µs: the floor is below the run"
    );
    assert!(t["cores_used"].is_null(), "{t}");
    assert!(
        t["cpu_unavailable"]
            .as_str()
            .unwrap_or("")
            .contains("100 ×"),
        "{t}"
    );
}

/// A planted 30 % serial section gives Karp–Flatt e within 0.05 of 0.30
/// over `conc:1:2:4:8`.
#[test]
fn planted_serial_section_karp_flatt() {
    let text = "print.props=false\nlog.step=0\nconcurrency=conc:1:2:4:8\n\
                { \"Rounds\" { Planted(30) } : 2 NewRound } : 4\n";
    let (_, out, j) = attribution(text);
    let sc = task(&j, "Planted(30)")["scaling"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(sc.len(), 4, "{out}");
    for p in sc.iter().filter(|p| p["p"].as_f64().unwrap() > 1.0) {
        let e = p["karp_flatt"].as_f64().unwrap();
        println!("p {} e {e:.4}", p["p"]);
        assert!((e - 0.30).abs() <= 0.05, "p {}: e {e}\n{out}", p["p"]);
    }
}

/// Scaling compares only rounds whose other by-round settings are equal,
/// and only runs that did not share the process (long-run step 2:
/// `engine/commit.alg` merged a `tx.size` 1 round into T(1) and printed
/// S(2) = 16.6). Here round 1 runs a 1 000 ms job at concurrency 1 and
/// rounds 2-5 a 100 ms job at 1, 2, 4, 8: merged, S(2) would be about
/// 8.5; held equal, e stays near the planted 0.30. `Sized(31)` runs only
/// as clones of a parallel sequence, so it has no scaling point.
#[test]
fn scaling_holds_the_other_round_settings_equal() {
    let text = "print.props=false\nlog.step=0\nconcurrency=conc:1:1:2:4:8\n\
                work.ms=w:1000:100:100:100:100\n\
                { \"Rounds\" { Sized(30) } : 2 [ \"Par\" { Sized(31) } ] : 2 NewRound } : 5\n";
    let (_, out, j) = attribution(text);
    let t = task(&j, "Sized(30)");
    assert_eq!(
        t["scaling_settings"],
        serde_json::json!(["work.ms=100"]),
        "{out}"
    );
    let sc = t["scaling"].as_array().unwrap().clone();
    assert_eq!(sc.len(), 4, "{out}");
    for p in sc.iter().filter(|p| p["p"].as_f64().unwrap() > 1.0) {
        let (c, s) = (p["p"].as_f64().unwrap(), p["speedup"].as_f64().unwrap());
        let e = p["karp_flatt"].as_f64().unwrap();
        println!("p {c} S {s:.3} e {e:.4}");
        assert!(s <= c, "p {c}: S {s} above p\n{out}");
        assert!((e - 0.30).abs() <= 0.06, "p {c}: e {e}\n{out}");
    }
    assert!(
        out.contains("scaling over the rounds with work.ms=100"),
        "{out}"
    );
    let par = task(&j, "Sized(31)");
    assert_eq!(par["scaling"], serde_json::json!([]), "{out}");
}

/// A planted O(n²) task over a size sweep written as named sequences
/// (`growth.sizes.<group>`, rmp #207) gives a growth exponent within 0.15
/// of 2.
#[test]
fn planted_quadratic_growth_over_named_sequences() {
    let text = "print.props=false\nlog.step=0\ngrowth.sizes.quad=Q1@100, Q2@200, Q3@400, Q4@800\n\
                { \"Q1\" Quad(100) } : 3\n{ \"Q2\" Quad(200) } : 3\n{ \"Q3\" Quad(400) } : 3\n{ \"Q4\" Quad(800) }\n";
    let (_, out, j) = attribution(text);
    let g = j["named_growth"].as_array().unwrap();
    assert_eq!(g.len(), 1, "{out}");
    let slope = g[0]["time"]["slope"].as_f64().unwrap();
    println!("growth exponent {slope:.4}");
    assert!((slope - 2.0).abs() <= 0.15, "slope {slope}\n{out}");
    assert_eq!(g[0]["time"]["n"], 4);
    assert!(out.contains("quad"), "{out}");
}

/// Each run ends with the opportunity list; every entry names figures.
#[test]
fn opportunity_list_names_figures() {
    let (_, _, j) = attribution("print.props=false\nlog.step=0\nBusy\nSleep\n");
    let o = j["opportunities"].as_array().unwrap();
    assert!(o.len() >= 2);
    let costs: Vec<u64> = o.iter().map(|x| x["cost_ns"].as_u64().unwrap()).collect();
    assert!(
        costs.windows(2).all(|w| w[0] >= w[1]),
        "ranked by cost: {costs:?}"
    );
    for x in o {
        let facts = x["facts"].as_array().unwrap();
        assert!(!facts.is_empty(), "{x}");
        assert!(
            facts
                .iter()
                .any(|f| f.as_str().unwrap().chars().any(|c| c.is_ascii_digit())),
            "{x}"
        );
    }
}

fn profile_alg() -> String {
    support::synthetic(20_000, 60_000)
        + "CreateDatabase\nBulkImport\n{ \"WCC\" Algorithm(083) } : 3\nCloseDatabase\n"
}

fn files_named(dir: &std::path::Path, pred: &dyn Fn(&str) -> bool) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else if pred(&p.file_name().unwrap().to_string_lossy()) {
                out.push(p);
            }
        }
    }
    out
}

/// `--profile cpu` on WCC: a flame graph whose stacks hold lpg symbols
/// (rmp #117), and lpg functions among the top functions attributed to
/// the WCC task (rmp #193).
#[test]
fn profile_cpu_on_wcc() {
    let work = Scratch::ram("b193-cpu");
    let r = bin(
        "pcpu",
        &profile_alg(),
        work.path(),
        &["--profile", "cpu"],
        &[],
    );
    assert!(r.ok, "{}", r.all());
    let svg = files_named(r.results.path(), &|n| n.ends_with(".svg"));
    assert_eq!(svg.len(), 1, "{}", r.all());
    let s = std::fs::read_to_string(&svg[0]).unwrap();
    assert!(s.contains("lpg::"), "no lpg symbol in the flame graph");
    let folded = files_named(r.results.path(), &|n| n.contains("folded"));
    assert!(!folded.is_empty());
    // Frame-pointer unwinding (long-run step 3): perf recorded frame-pointer
    // call chains, and the stacks resolve callers through lpg, from the
    // algorithm up to the session that called it (without frame pointers
    // the chains stopped at lpg's first frame; DWARF unwinding stopped
    // inside tokio's stacks in long-run step 2).
    let data = files_named(r.results.path(), &|n| n == "perf.data");
    let evlist = std::process::Command::new("perf")
        .args(["evlist", "-v", "-i"])
        .arg(&data[0])
        .output()
        .unwrap();
    let evlist = String::from_utf8_lossy(&evlist.stdout);
    // Frame-pointer call chains: CALLCHAIN without the user registers and
    // stack copy that DWARF unwinding records.
    assert!(
        evlist.contains("CALLCHAIN") && !evlist.contains("STACK_USER"),
        "{evlist}"
    );
    let stacks = std::fs::read_to_string(&folded[0]).unwrap();
    let deep = stacks.lines().any(|l| {
        let frames = l.rsplit_once(' ').map_or(l, |(f, _)| f);
        let lpg: std::collections::BTreeSet<&str> =
            frames.split(';').filter(|f| f.contains("lpg::")).collect();
        frames.contains("lpg::algo::") && frames.contains("lpg::api::") && lpg.len() >= 4
    });
    assert!(
        deep,
        "no stack resolves an lpg::algo frame up to lpg::api (callers missing)"
    );
    let hot = r
        .stdout
        .split("------------> Functions per task")
        .nth(1)
        .unwrap_or_else(|| panic!("{}", r.all()));
    let wcc = hot
        .split("  Algorithm(083):")
        .nth(1)
        .unwrap_or_else(|| panic!("{hot}"));
    let block: String = wcc.lines().take(21).collect::<Vec<_>>().join("\n");
    assert!(
        block.contains("lpg::"),
        "no lpg function in the top functions of WCC:\n{block}"
    );
    assert!(
        block.contains("self") && block.contains("inclusive"),
        "{block}"
    );
}

/// The CPU post-processing reads `perf.script` one line at a time and
/// stores each function name once (long-run step 3: a 7-minute profile's
/// 5.5 GB script, read whole and kept as one string per frame, was
/// OOM-killed in the run's 8 GiB scope). A 30 000-sample script of about
/// 70 MB must be attributed with a heap peak under a quarter of its size,
/// with every sample counted and the leaf named.
#[test]
fn cpu_post_processing_streams_the_perf_script() {
    use std::io::Write as _;
    let dir = Scratch::ram("b193-stream");
    let (samples, depth) = (30_000u64, 30usize);
    let t0 = 1_000_000_000_000u64; // 1000 s, CLOCK_MONOTONIC ns
    {
        let f = std::fs::File::create(dir.path().join("perf.script")).unwrap();
        let mut w = std::io::BufWriter::new(f);
        for i in 0..samples {
            let t = t0 + i * 1_000_000;
            writeln!(
                w,
                "lpg-bench 4242/4243 {}.{:09}: 250000 cpu-clock:ppp:",
                t / 1_000_000_000,
                t % 1_000_000_000
            )
            .unwrap();
            for d in 0..depth {
                writeln!(
                    w,
                    "\t    55d0c0{d:04x} lpg::algo::paths::frame_{d}<u32>::{{closure#0}}+0x1a (/dev/shm/lpg-target/lab/lpg-bench)"
                )
                .unwrap();
            }
            writeln!(w).unwrap();
        }
    }
    let size = std::fs::metadata(dir.path().join("perf.script"))
        .unwrap()
        .len();
    let end = t0 + samples * 1_000_000;
    std::fs::write(
        dir.path().join("results.jsonl"),
        format!(
            "{{\"type\":\"task_stat\",\"run\":1,\"name\":\"Walk\",\"mono_start_ns\":{t0},\"mono_end_ns\":{end}}}\n"
        ),
    )
    .unwrap();
    let window = mod_alloc::Profiler::start();
    let out = lpg_bench::attrib::hot::post_process(dir.path(), false).unwrap();
    let peak = window.stop().peak_bytes;
    assert!(out.contains(&format!("Walk: {samples} samples")), "{out}");
    assert!(out.contains("100.0 %  lpg::algo::paths::frame_0"), "{out}");
    assert!(
        peak < size / 4,
        "heap peak {peak} B for a {size} B perf.script (limit {} B)",
        size / 4
    );
}

/// Heap post-processing streams the heaptrack recording (rmp #193 defect
/// (c), #217): the whole decompressed text was read into one string, which
/// was killed at 4 GiB and 8 GiB on a 139 MB recording (rmp #221 FINDING
/// 1888). A recording of about 16 MB, almost all allocation events, must
/// be attributed with a heap peak under a quarter of its size, every event
/// counted and its site named.
#[test]
fn heap_post_processing_streams_the_recording() {
    use std::io::Write as _;
    let dir = Scratch::ram("b217-heap-stream");
    let events = 4_000_000u64;
    let base = lpg_bench::ext::MARKER_BASE as u64;
    {
        let f = std::fs::File::create(dir.path().join("heaptrack.test")).unwrap();
        let mut w = std::io::BufWriter::new(f);
        // Strings 1..3, instruction pointers 1..2, traces 1..2 (the site
        // under Rust's global allocator, rmp #328), infos 0..2 (run 1's
        // markers, a 64-byte allocation).
        writeln!(w, "s 9 lpg-bench").unwrap();
        writeln!(w, "s 17 lpg::walk::site_a").unwrap();
        writeln!(w, "s c __rust_alloc").unwrap();
        writeln!(w, "i 55d0c00010 1 3").unwrap();
        writeln!(w, "i 55d0c00020 1 2").unwrap();
        writeln!(w, "t 2 0").unwrap();
        writeln!(w, "t 1 1").unwrap();
        writeln!(w, "a {:x} 1", base + 2).unwrap();
        writeln!(w, "a {:x} 1", base + 3).unwrap();
        writeln!(w, "a 40 2").unwrap();
        writeln!(w, "+ 0").unwrap();
        for _ in 0..events {
            writeln!(w, "+ 2").unwrap();
        }
        writeln!(w, "+ 1").unwrap();
    }
    let size = std::fs::metadata(dir.path().join("heaptrack.test"))
        .unwrap()
        .len();
    std::fs::write(
        dir.path().join("results.jsonl"),
        "{\"type\":\"task_stat\",\"run\":1,\"name\":\"Walk\",\"mono_start_ns\":1,\"mono_end_ns\":2}\n",
    )
    .unwrap();
    let window = mod_alloc::Profiler::start();
    let out = lpg_bench::attrib::hot::post_process(dir.path(), true).unwrap();
    let peak = window.stop().peak_bytes;
    assert!(
        out.contains(&format!("Walk: {events} allocations, {} B", 64 * events)),
        "{out}"
    );
    assert!(out.contains("lpg::walk::site_a"), "{out}");
    assert!(
        peak < size / 4,
        "heap peak {peak} B for a {size} B recording (limit {} B)",
        size / 4
    );
}

/// The post-processing keeps a run's name and times, not its results line
/// (rmp #488: the parsed lines of 732 269 runs, 1.5 GB of text, passed an
/// 8 GiB cap and the hot spot report was lost). Both readers of the results
/// file, the CPU pass and the report, must attribute a file of 800 000
/// runs with a heap peak under 200 bytes per run.
#[test]
fn post_processing_drops_the_results_lines_it_read() {
    use std::io::Write as _;
    let dir = Scratch::disk("b488-lines");
    let runs = 800_000u64;
    let t0 = 1_000_000_000_000u64; // 1000 s, CLOCK_MONOTONIC ns
    {
        let f = std::fs::File::create(dir.path().join("results.jsonl")).unwrap();
        let mut w = std::io::BufWriter::new(f);
        // The run i takes the i-th microsecond; the last has its own name.
        for i in 0..runs {
            let (start, name) = (t0 + i * 1000, if i + 1 < runs { "Op" } else { "Last" });
            writeln!(
                w,
                "{{\"type\":\"task_stat\",\"run\":{i},\"name\":\"{name}\",\"mono_start_ns\":{start},\"mono_end_ns\":{}}}",
                start + 999
            )
            .unwrap();
        }
        writeln!(
            w,
            "{{\"type\":\"attribution\",\"opportunities\":[{{\"task\":\"Last\",\"cost_ns\":7,\"facts\":[\"a planted fact\"]}}]}}"
        )
        .unwrap();
        w.flush().unwrap();
    }
    let limit = 200 * runs;

    // The CPU pass reads the runs first; there is no recording to go on with.
    let window = mod_alloc::Profiler::start();
    lpg_bench::attrib::hot::stream_cpu_profile(dir.path()).unwrap_err();
    let peak = window.stop().peak_bytes;
    assert!(
        peak < limit,
        "CPU pass: heap peak {peak} B (limit {limit} B)"
    );

    // The markers of the last run around one allocation of 64 bytes, under
    // Rust's global allocator.
    let marker = lpg_bench::ext::MARKER_BASE as u64 + 2 * (runs - 1);
    std::fs::write(
        dir.path().join("heaptrack.test"),
        format!(
            "s 9 lpg-bench\ns 11 lpg::walk::site_a\ns c __rust_alloc\n\
             i 55d0c00010 1 3\ni 55d0c00020 1 2\nt 2 0\nt 1 1\n\
             a {marker:x} 1\na {:x} 1\na 40 2\n+ 0\n+ 2\n+ 1\n",
            marker + 1
        ),
    )
    .unwrap();
    let window = mod_alloc::Profiler::start();
    let out = lpg_bench::attrib::hot::post_process(dir.path(), true).unwrap();
    let peak = window.stop().peak_bytes;
    assert!(out.contains("Last: 1 allocations, 64 B"), "{out}");
    assert!(out.contains("a planted fact"), "{out}");
    assert!(peak < limit, "report: heap peak {peak} B (limit {limit} B)");
}

/// A kernel frame perf could not symbolise is named as a kernel frame,
/// not `[unknown] [unknown]` (long-run step 3: 49.4 % of Portal PageRank's
/// self samples, kernel time inside `pread`, were printed as unknown).
#[test]
fn unsymbolised_kernel_frames_are_named_kernel() {
    let dir = Scratch::ram("b193-kernel");
    std::fs::write(
        dir.path().join("perf.script"),
        "lpg-bench 1/2 10.000001: 1 cycles:\n\
         \tffffffffb758e83a [unknown] ([unknown])\n\
         \t    7d75955041cc __libc_pread+0x1c (/usr/lib/x86_64-linux-gnu/libc.so.6)\n\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("results.jsonl"),
        "{\"type\":\"task_stat\",\"run\":1,\"name\":\"Read\",\"mono_start_ns\":10000000000,\"mono_end_ns\":10000002000}\n",
    )
    .unwrap();
    let out = lpg_bench::attrib::hot::post_process(dir.path(), false).unwrap();
    assert!(out.contains("100.0 %  [kernel] (unsymbolised"), "{out}");
    assert!(!out.contains("[unknown] [unknown]"), "{out}");
}

/// `--profile heap`: a heaptrack file outside the repository and the top
/// allocation sites of the WCC task.
#[test]
fn profile_heap_on_wcc() {
    let work = Scratch::ram("b193-heap");
    let r = bin(
        "pheap",
        &profile_alg(),
        work.path(),
        &["--profile", "heap"],
        &[],
    );
    assert!(r.ok, "{}", r.all());
    let ht = files_named(r.results.path(), &|n| {
        n.starts_with("heaptrack") || n.contains(".zst") || n.contains(".gz")
    });
    assert!(!ht.is_empty(), "no heaptrack file\n{}", r.all());
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    assert!(!ht[0].canonicalize().unwrap().starts_with(&repo));
    let hot = r
        .stdout
        .split("------------> Allocation sites per task")
        .nth(1)
        .unwrap_or_else(|| panic!("{}", r.all()));
    let wcc = hot
        .split("  Algorithm(083):")
        .nth(1)
        .unwrap_or_else(|| panic!("{hot}"));
    let block: String = wcc.lines().take(21).collect::<Vec<_>>().join("\n");
    println!("{block}");
    // Sites are named (demangled) and the allocator frames are skipped
    // (rmp #193 FINDING): lpg functions, no `__rust_alloc` shim.
    assert!(block.contains("lpg::"), "allocation sites of WCC:\n{block}");
    assert!(
        !block.contains("rust_alloc") && !block.contains("_RNv"),
        "{block}"
    );
}

/// The heaptrack parser demangles Rust symbols and skips allocator frames
/// (rmp #193 FINDING): the site of an allocation made through
/// `__rust_alloc` from `lpg::storage::pool::Pool::fetch` is that function.
#[test]
fn heap_sites_are_demangled_and_skip_the_allocator() {
    let base = 123_456_789u64;
    let text = format!(
        "v 10100 2\ns 9 lpg-bench\ns c __rust_alloc\ns 2f _ZN3lpg7storage4pool4Pool5fetch17h0123456789abcdefE\ns 4 main\n\
         i 1000 1 2\ni 2000 1 3\ni 3000 1 4\n\
         t 3 0\nt 2 1\nt 1 2\n\
         a {:x} 1\na 40 3\na {:x} 1\n\
         + 0\n+ 1\n+ 2\n",
        base,
        base + 1
    );
    let names: std::collections::BTreeMap<u64, String> = [(0, "Task".to_owned())].into();
    let out = lpg_bench::attrib::hot::attribute_heap(&text, &names, base as usize).unwrap();
    let t = &out["Task"];
    assert_eq!((t.allocations, t.bytes), (1, 64));
    assert_eq!(
        t.sites.get("lpg::storage::pool::Pool::fetch"),
        Some(&(1, 64)),
        "{:?}",
        t.sites
    );
}

/// The stated complexity of an entry (rmp #128 study table, generated
/// into `algs/algorithms/complexity.tsv`) and its exponent in n + m
/// (coordinator DECISION 1617 point 3).
#[test]
fn stated_complexity_lookup_and_exponent() {
    use lpg_bench::attrib::{stated_exponent, stated_text};
    use lpg_bench::tasks::algo::stated_complexity;
    assert_eq!(stated_complexity("011").as_deref(), Some("O(n²)"));
    assert_eq!(stated_complexity("083").as_deref(), Some("O(D · m)"));
    assert_eq!(stated_complexity("001").as_deref(), Some("O(n + m)"));
    assert!(stated_complexity("999").is_none());
    for (text, want) in [
        ("O(n + m)", Some(1.0)),
        ("O(n²)", Some(2.0)),
        ("O(n³), as 076", Some(3.0)),
        ("O(n · m)", Some(2.0)),
        ("O((n + m) log n)", Some(1.0)),
        ("O(n · (n + m))", Some(2.0)),
        (
            "O(n^1.14) empirical, O(n · k² · ρ) per iteration",
            Some(1.14),
        ),
        ("O(D · m)", None),
        ("O(I · (n + m))", None),
        ("O(deg(a) + deg(b))", None),
        ("VF2", None),
    ] {
        assert_eq!(stated_exponent(text), want, "{text}");
    }
    let t = stated_text(Some("O(n²)"), Some(2.1));
    assert!(
        t.contains("exponent 2 in the size n + m") && t.contains("fitted − stated = +0.100"),
        "{t}"
    );
    assert!(stated_text(Some("O(D · m)"), Some(1.0)).contains("no single exponent"));
    assert!(stated_text(None, None).contains("not an Algorithm entry"));
}

/// The growth panel of an Algorithm task over size rounds prints the
/// fitted exponent next to the stated complexity.
#[test]
fn growth_panel_prints_fitted_and_stated() {
    let work = Scratch::ram("b193-stated");
    let text = "print.props=false\nlog.step=0\ngraph.source=synthetic\nsynthetic.nodes=n:1000:2000:4000\n\
                synthetic.edges=m:2000:4000:8000\nsynthetic.types=1\nsynthetic.skew=0\nbatch.size=5000\nmemory.cap=64M\n\
                { \"SizeRounds\" ResetSystemErase CreateDatabase BulkImport { Algorithm(083) } : 2 CloseDatabase NewRound } : 3\n";
    let mut b = Benchmark::from_text(
        text,
        &[],
        &Registry::builtin(),
        support::opts_in(1, work.path()),
    )
    .unwrap();
    b.execute().unwrap();
    let (out, j, _) = lpg_bench::attrib::section(b.run_data());
    let t = task(&j, "Algorithm(083)");
    assert_eq!(t["growth"]["stated_complexity"], "O(D · m)", "{out}");
    assert!(t["growth"]["time"]["slope"].is_number(), "{out}");
    let panel = out
        .split("  Algorithm(083):")
        .nth(1)
        .unwrap_or_else(|| panic!("{out}"));
    let line = panel
        .lines()
        .find(|l| l.contains("growth exponent: time"))
        .unwrap_or_else(|| panic!("{out}"));
    assert!(
        line.contains("stated complexity O(D · m) (rmp #128 study table)"),
        "{line}"
    );
}

/// Report audit (rmp #193): the phase split of an algorithm call.
#[test]
fn phase_split_states_the_shares_and_the_rest() {
    use lpg_bench::attrib::phase_split;
    let s = phase_split(1000.0e6, 900.0e6, 50.0e6);
    assert_eq!(s.projection_share, Some(0.9));
    let t = s.text(2);
    assert!(
        t.contains("projection 90.0 %")
            && t.contains("compute 5.0 %")
            && t.contains("5.0 % = 25.000 ms per run"),
        "{t}"
    );
    assert_eq!(phase_split(0.0, 0.0, 0.0).projection_share, None);
}

/// Report audit (rmp #193, #192): an algorithm record states, from
/// measured data, its phase shares, its memory and I/O per run (peak RSS,
/// heap, lpg storage by file kind, process bytes, spill, I/O wait with its
/// reason) and its cache use; the opportunity list names the peak RSS.
#[test]
fn algorithm_record_states_phases_memory_io_and_cache_use() {
    let work = Scratch::ram("b193-record");
    let text = support::synthetic(5_000, 15_000)
        + "CreateDatabase\nBulkImport\n{ \"WCC\" Algorithm(083) } : 2\nCloseDatabase\n";
    let r = bin("record", &text, work.path(), &[], &[]);
    assert!(r.ok, "{}\n{}", r.stdout, r.stderr);
    let out = &r.stdout;
    let attribution = out
        .split("Hot spot attribution (rmp #193)")
        .nth(1)
        .unwrap_or_else(|| panic!("no attribution section\n{out}"));
    let rec: String = attribution
        .lines()
        .skip_while(|l| *l != "  Algorithm(083):")
        .take_while(|l| *l == "  Algorithm(083):" || l.starts_with("    "))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!rec.is_empty(), "no Algorithm(083) panel\n{out}");
    for want in [
        "of elapsed: projection ",
        "outside both (bind, plan, result rows, API)",
        "memory and I/O per run: peak RSS ",
        "MiB above the run's start, from ",
        "MiB at the start (VmHWM and VmRSS of each run, mean)",
        "heap: ",
        "above the run's start, from ",
        "framework allocations inside the window ",
        "lpg storage: ",
        "process (whole process, the framework's I/O included): rchar ",
        "read_bytes ",
        "spill ",
        "I/O wait ",
        "cache use: ",
    ] {
        assert!(rec.contains(want), "{want:?} missing in\n{rec}");
    }
    // A verdict, not n/a: an absent re-read delta is 0 when the task made
    // pool requests (lpg publishes it with the hits).
    assert!(
        [
            "cache use: reused",
            "cache use: statement only",
            "cache use: evicted unused"
        ]
        .iter()
        .any(|v| rec.contains(v)),
        "{rec}"
    );
    assert!(
        out.contains("cache use: ") && out.contains("cache.unused.high 0.5"),
        "cache section: {out}"
    );
    let attr = r
        .lines
        .iter()
        .find(|l| l["type"] == "attribution")
        .expect("attribution record");
    let opp = attr["opportunities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["task"] == "Algorithm(083)")
        .expect("Algorithm(083) in the opportunity list");
    assert!(
        opp["facts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f.as_str().unwrap().starts_with("peak RSS ")),
        "{opp}"
    );
}

/// Report audit (rmp #193): size rounds fit their growth exponent from the
/// graph each round loaded, also when a later `SetProp` changes
/// `graph.source` (every family file does; their SizeRounds printed no
/// growth exponent).
#[test]
fn size_rounds_fit_growth_after_a_later_source_change() {
    let work = Scratch::ram("b193-sizes");
    let text = "print.props=false\nlog.step=0\ngraph.source=synthetic\nsynthetic.types=2\n\
                concurrency=conc:1:2\n\
                synthetic.skew=1.0\nbatch.size=5000\nmemory.cap=64M\n\
                SetProp(synthetic.nodes, n:500:1000:2000)\nSetProp(synthetic.edges, m:1000:2000:4000)\n\
                { \"SizeRounds\" ResetSystemErase CreateDatabase BulkImport \
                { \"W\" Algorithm(083, concurrency=1) } : 2 CloseDatabase NewRound } : 3\n\
                OpenDatabase\n{ \"Later\" Algorithm(083) NewRound } : 2\nCloseDatabase\n\
                SetProp(graph.source, graphalytics:example-directed)\n";
    let r = bin("sizes", text, work.path(), &[], &[]);
    assert!(r.ok, "{}\n{}", r.stdout, r.stderr);
    let attr = r
        .lines
        .iter()
        .find(|l| l["type"] == "attribution")
        .expect("attribution record");
    let t = task(attr, "Algorithm(083, concurrency=1)");
    assert_eq!(t["growth"]["time"]["n"], 3, "{t}\n{}", r.stdout);
    // Rounds without a load ran on the last graph loaded: one size, no fit.
    let later = task(attr, "Algorithm(083)");
    assert!(later["growth"]["time"].is_null(), "{later}\n{}", r.stdout);
    // Its two rounds differ in `concurrency` and in the size properties
    // by round, but ran on the same graph: one scaling group, S(2) given.
    let sc = later["scaling"].as_array().unwrap();
    assert_eq!(sc.len(), 2, "{later}\n{}", r.stdout);
    assert!(sc[1]["speedup"].as_f64().is_some(), "{later}");
}

/// Report audit (rmp #193): a task that read its spill files many times
/// the bytes it wrote gets the re-read fact; one below the floor or the
/// ratio does not.
#[test]
fn spill_rereads_are_an_opportunity_fact() {
    use lpg_bench::attrib::{SPILL_REREAD_MIN, spill_reread};
    use lpg_bench::probes::storage::{FileKind, StorageCounts};
    let (b, _, _) = support::run("print.props=false\nlog.step=0\nCount\n", 1);
    let mut s = support::stats_of(&b, "Count").remove(0);
    let spill = FileKind::ALL
        .iter()
        .position(|k| *k == FileKind::Spill)
        .unwrap();
    let mut st = StorageCounts::default();
    st.kinds[spill].read_bytes = 1 << 30;
    st.kinds[spill].reads = 1 << 17;
    st.kinds[spill].write_bytes = 1 << 20;
    s.resources.storage = Ok(st);
    let f = spill_reread(&s).expect("a fact");
    assert!(
        f.contains("1024 ×") && f.contains("1073741824 B in 131072 reads per run"),
        "{f}"
    );
    st.kinds[spill].read_bytes = SPILL_REREAD_MIN - 1;
    s.resources.storage = Ok(st);
    assert_eq!(spill_reread(&s), None);
    st.kinds[spill].read_bytes = 1 << 30;
    st.kinds[spill].write_bytes = 1 << 28;
    s.resources.storage = Ok(st);
    assert_eq!(spill_reread(&s), None, "4 × is below 10 ×");
}

/// Report audit (rmp #193): a scaling point above the CPUs the process
/// may run on is marked, not presented as scaling.
#[test]
fn scaling_above_the_allowed_cpus_is_marked() {
    use lpg_bench::attrib::above_cpus;
    assert!(above_cpus(16.0, Some(5)).contains("above the 5 CPUs"));
    assert_eq!(above_cpus(4.0, Some(5)), "");
    assert_eq!(above_cpus(16.0, None), "");
}

/// Report audit (rmp #193): a serial sequence states how much of its
/// elapsed time its children's measured runs account for; time spent in
/// the children's unmeasured setup is named as such.
#[test]
fn sequences_state_their_measured_children_share() {
    let (_, text, j) = attribution("print.props=false\nlog.step=0\n{ \"S\" Busy Sleep } : 2\n");
    let seq: String = text
        .lines()
        .skip_while(|l| *l != "  S_2 (sequence):")
        .take_while(|l| *l == "  S_2 (sequence):" || l.starts_with("    "))
        .collect::<Vec<_>>()
        .join("\n");
    let line = seq
        .lines()
        .find(|l| {
            l.trim_start()
                .starts_with("children: their measured runs are ")
        })
        .unwrap_or_else(|| panic!("{seq}"));
    let pct: f64 = line
        .split("are ")
        .nth(1)
        .and_then(|x| x.split(' ').next())
        .and_then(|x| x.parse().ok())
        .unwrap();
    // Busy and Sleep are measured; only probes lie between them.
    assert!(pct > 90.0 && pct <= 100.0, "{line}");
    assert!(task(&j, "S_2")["sequence"].as_bool().unwrap());
}

/// Report audit (rmp #193): a child run that timed out is measured time
/// of its sequence, not time outside the children.
#[test]
fn timed_out_children_count_as_measured() {
    let (_, text, _) =
        attribution("print.props=false\nlog.step=0\ntask.timeout=5ms\n{ \"T\" Sleep } : 2\n");
    assert!(text.contains("timed out"), "{text}");
    let line = text
        .lines()
        .skip_while(|l| *l != "  T_2 (sequence):")
        .find(|l| {
            l.trim_start()
                .starts_with("children: their measured runs are ")
        })
        .unwrap_or_else(|| panic!("{text}"));
    let pct: f64 = line
        .split("are ")
        .nth(1)
        .and_then(|x| x.split(' ').next())
        .and_then(|x| x.parse().ok())
        .unwrap();
    assert!(pct > 90.0, "{line}");
}

/// rmp #247: a run whose phase histograms hold several samples is split by
/// the samples' sums, also after its deltas are aggregated: the shares
/// equal the sum ratios.
#[test]
fn phase_shares_come_from_histogram_sums_with_several_samples() {
    use lpg_bench::attrib::{hist_sum, phase_split};
    use lpg_bench::probes::Resources;
    use lpg_bench::probes::metrics::{HistDelta, MetricDelta};
    let run = |proj: &[u64], comp: &[u64]| {
        let mut r = Resources::default();
        for (name, v) in [
            ("algorithm.projection.duration", proj),
            ("algorithm.compute.duration", comp),
        ] {
            let mut h = HistDelta::default();
            for x in v {
                h.record(*x);
            }
            r.metrics.insert(name.to_owned(), MetricDelta::Histogram(h));
        }
        r
    };
    let mut agg = run(&[10_000_000, 30_000_000, 20_000_000], &[100_000_000; 4]);
    agg.add(&run(&[40_000_000], &[150_000_000, 50_000_000]));
    let (p, pn) = hist_sum(&agg.metrics, "algorithm.projection.duration")
        .unwrap()
        .unwrap();
    let (c, cn) = hist_sum(&agg.metrics, "algorithm.compute.duration")
        .unwrap()
        .unwrap();
    assert_eq!((p, pn, c, cn), (100_000_000, 4, 600_000_000, 6));
    let elapsed = 1_000_000_000.0;
    let s = phase_split(elapsed, p as f64, c as f64);
    assert_eq!(s.projection_share, Some(0.1));
    let t = s.text(2);
    assert!(t.contains("projection 10.0 %, compute 60.0 %"), "{t}");
}
