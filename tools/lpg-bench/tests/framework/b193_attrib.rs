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
    assert_eq!(off_cpu_share(250_000, 1_000_000_000), Some(0.75));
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
