//! rmp #192: the cache verdict rules and the knee (pure), `CacheSweep` on
//! persistent storage, `--trace io`. The cold/warm verdicts are checked
//! with the rmp #119 cold scan (`b119_db`).

use lpg_bench::Benchmark;
use lpg_bench::cache::{
    Counts, Knee, Thresholds, Use, Verdict, cache_use, diagnose, knee, steps_past_knee,
};
use lpg_bench::task::Registry;

use crate::support::{self, Scratch, bin};

fn c(hits: u64, faults: u64, evictions: u64, read_bytes: u64, rchar: u64) -> Counts {
    Counts {
        hits,
        faults,
        evictions,
        flushes: 0,
        evicted_unused: Some(0),
        read_bytes,
        rchar,
        ..Counts::default()
    }
}

#[test]
fn each_verdict_names_its_rule_and_figures() {
    let t = Thresholds::default();
    let cases = [
        (
            c(10, 5000, 5000, 1 << 20, 1 << 20),
            Verdict::Thrashing,
            "evictions/fault ≥ cache.thrash 0.9",
        ),
        (
            c(10, 500, 450, 1 << 20, 1 << 20),
            Verdict::DiskBound,
            "read_bytes > cache.disk.min",
        ),
        (
            c(10, 500, 0, 0, 1 << 20),
            Verdict::PoolBound,
            "hit ratio < cache.hit.low 0.9 and read_bytes ≤",
        ),
        (
            c(9000, 1000, 0, 100, 1 << 20),
            Verdict::Cached,
            "hit ratio ≥ cache.hit.low 0.9 and read_bytes ≤",
        ),
        (
            c(9000, 10, 0, 1 << 20, 1 << 20),
            Verdict::None,
            "for the pool's few faults (a cold OS cache) or for other files",
        ),
    ];
    for (counts, want, rule) in cases {
        let d = diagnose(&counts, &t);
        assert_eq!(d.verdict, Ok(want), "{counts:?}: {d:?}");
        assert!(d.rule.contains(rule), "{want:?}: {}", d.rule);
        assert!(
            d.figures
                .contains(&format!("hits {} faults {}", counts.hits, counts.faults)),
            "{}",
            d.figures
        );
        assert!(d.figures.contains("read_bytes") && d.figures.contains("rchar"));
    }
    // Hit ratio exactly at cache.hit.low is cached (≥), thrashing needs
    // cache.min.faults faults.
    assert_eq!(
        diagnose(&c(900, 100, 0, 0, 1000), &t).verdict,
        Ok(Verdict::Cached)
    );
    assert_eq!(
        diagnose(&c(0, 999, 999, 0, 1000), &t).verdict,
        Ok(Verdict::PoolBound)
    );
    assert!(
        diagnose(&c(0, 0, 0, 5, 10), &t).verdict.is_err(),
        "no pool request: unavailable"
    );
    assert_eq!(
        lpg_bench::cache::pool_hit_ratio(&c(3, 1, 0, 0, 0)),
        Some(0.75)
    );
    assert_eq!(
        lpg_bench::cache::os_hit_ratio(&c(0, 0, 0, 25, 100)),
        Some(0.75)
    );
}

#[test]
fn knee_is_the_smallest_cap_whose_next_step_cuts_little() {
    assert_eq!(
        knee(&[(10, 1.0), (20, 0.5), (40, 0.49), (80, 0.1)], 5.0),
        Knee::At(20)
    );
    assert_eq!(
        knee(&[(40, 0.49), (10, 1.0), (20, 0.5)], 5.0),
        Knee::At(20),
        "sorted by cap"
    );
    assert_eq!(
        knee(&[(10, 1.0), (20, 0.5), (40, 0.1)], 5.0),
        Knee::NotReached
    );
    assert_eq!(
        knee(&[(10, 0.0), (20, 0.0)], 5.0),
        Knee::At(10),
        "no fault: nothing to cut"
    );
    assert_eq!(knee(&[(10, 1.0)], 5.0), Knee::TooFewPoints);
}

/// A later step that still cuts faults per operation by the threshold or
/// more is reported with the knee: the text no longer says that more cache
/// does not pay back (long-run step 2: `engine/cache.alg` ScanWarm went
/// from 701 faults at 10 % to 0 at 100 % under that sentence).
#[test]
fn steps_past_the_knee_that_still_cut_are_reported() {
    let pts = [(10, 1.0), (20, 0.5), (40, 0.49), (80, 0.1)];
    assert_eq!(knee(&pts, 5.0), Knee::At(20));
    let later = steps_past_knee(&pts, 20, 5.0);
    assert_eq!(later.len(), 1, "{later:?}");
    assert_eq!((later[0].0, later[0].1), (40, 80));
    assert!((later[0].2 - 100.0 * 0.39 / 0.49).abs() < 1e-9, "{later:?}");
    // A convex curve has none.
    assert!(steps_past_knee(&[(10, 1.0), (20, 0.99), (40, 0.985)], 10, 5.0).is_empty());
    // A step from zero faults cuts nothing.
    assert!(steps_past_knee(&[(10, 0.0), (20, 0.0)], 10, 5.0).is_empty());
}

/// `CacheSweep` of a name no task ran fails the run and names the
/// reported names that start with it (a sequence repeated N times is
/// `name_N`); it used to print "fewer than two caps were measured".
#[test]
fn cache_sweep_of_a_name_no_task_ran_fails() {
    let work = Scratch::ram("b192-noname");
    let text = support::synthetic(1_000, 1_000)
        + "CreateDatabase\nBulkImport\n{ \"Scan\" ScanLabel(label=N) } : 3\nCacheSweep(Scan)\n";
    let mut b = Benchmark::from_text(
        &text,
        &[],
        &Registry::builtin(),
        support::opts_in(1, work.path()),
    )
    .unwrap();
    let e = b.execute().unwrap_err().to_string();
    assert!(
        e.contains("CacheSweep(Scan): no task of that name ran") && e.contains("Scan_3"),
        "{e}"
    );
}

/// `CacheSweep` over `memory.cap` 1 %, 10 %, 50 % and 100 % of the
/// database size, on persistent storage: faults per operation do not
/// increase with the cap, and the sweep names a knee.
#[test]
fn cache_sweep_on_persistent_storage() {
    let work = Scratch::disk("b192-sweep");
    let text = support::synthetic(100_000, 100_000)
        + "CreateDatabase\nBulkImport\nCloseDatabase\n\
           SetProp(memory.cap, cap:1%:10%:50%:100%)\n\
           { \"Caps\"\n  OpenDatabase\n  { \"Scan\" ScanLabel(label=N) } : 3\n  CloseDatabase\n  NewRound\n} : 4\n\
           CacheSweep(Scan_3)\n";
    let mut b = Benchmark::from_text(
        &text,
        &[],
        &Registry::builtin(),
        support::opts_in(1, work.path()),
    )
    .unwrap();
    b.execute().unwrap();
    let sweep = b
        .run_data()
        .reports()
        .into_iter()
        .find(|r| r["type"] == "cache_sweep")
        .expect("a CacheSweep report");
    println!("{sweep:#}");
    let pts = sweep["points"].as_array().unwrap();
    assert_eq!(pts.len(), 4, "{sweep}");
    let db = pts[0]["db_bytes"].as_u64().unwrap();
    assert!(
        db > pts[0]["cap"].as_u64().unwrap(),
        "the graph is larger than the smallest cap"
    );
    let caps: Vec<u64> = pts.iter().map(|p| p["cap"].as_u64().unwrap()).collect();
    assert!(caps.windows(2).all(|w| w[0] < w[1]), "{caps:?}");
    let fpo: Vec<f64> = pts
        .iter()
        .map(|p| p["faults_per_op"].as_f64().unwrap())
        .collect();
    assert!(fpo[0] > 0.0, "a 1 % cap faults: {fpo:?}");
    assert!(
        fpo.windows(2).all(|w| w[1] <= w[0]),
        "non-increasing: {fpo:?}"
    );
    assert!(sweep["knee_cap"].as_u64().is_some(), "{sweep}");
    assert!(
        sweep["knee"]
            .as_str()
            .unwrap()
            .starts_with("knee at memory.cap")
    );
}

/// `--trace io` writes the strace syscall table outside the repository.
#[test]
fn trace_io_writes_a_syscall_table() {
    let work = Scratch::ram("b192-trace");
    let text = support::synthetic(1_000, 1_000)
        + "CreateDatabase\nBulkImport\nCheckpoint\nCloseDatabase\n";
    let r = bin("trace", &text, work.path(), &["--trace", "io"], &[]);
    assert!(r.ok, "{}", r.all());
    let mut found = None;
    let mut stack = vec![r.results.path().to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else if std::fs::read_to_string(&p)
                .is_ok_and(|t| t.contains("% time") && t.contains("syscall"))
            {
                found = Some(p);
            }
        }
    }
    let p = found.unwrap_or_else(|| panic!("no syscall table\n{}", r.all()));
    let t = std::fs::read_to_string(&p).unwrap();
    assert!(t.contains("pwrite64") || t.contains("write"), "{t}");
    assert!(t.contains("fdatasync") || t.contains("fsync"), "{t}");
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    assert!(
        !p.canonicalize().unwrap().starts_with(&repo),
        "{}",
        p.display()
    );
}

/// rmp #124 AC: `engine/cache.alg` reports more page-cache faults at 1 %
/// than at 10 % of the database, and more at 10 % than at 100 %. Its cold
/// reads touched about 700 pages, which fit the 10 % cap, so the caps did
/// not order them (long-run step 2: ScanCold 701 / 700 / 700). The shipped
/// file, scaled down tenfold (graph and operations), on persistent
/// storage: the cold expansions and lookups fault strictly less at each
/// larger cap.
#[test]
fn cache_alg_cold_reads_order_faults_by_cap() {
    let work = Scratch::disk("b192-cache-alg");
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("algs/engine/cache.alg");
    let shipped = std::fs::read_to_string(&path).unwrap();
    let mut text = shipped.clone();
    for (from, to) in [
        ("synthetic.nodes=1000000", "synthetic.nodes=100000"),
        ("synthetic.edges=4000000", "synthetic.edges=400000"),
        ("cache.residency=true", "cache.residency=false"),
        (": 20000", ": 2000"),
        ("_20000)", "_2000)"),
    ] {
        assert!(text.contains(from), "cache.alg has no {from:?}");
        text = text.replace(from, to);
    }
    text.insert_str(0, "print.props=false\n");
    let mut b = Benchmark::from_text(
        &text,
        &[],
        &Registry::builtin(),
        support::opts_in(1, work.path()),
    )
    .unwrap();
    b.execute().unwrap();
    let stats = b.run_data().points().task_stats();
    for name in ["ExpandCold_2000", "PointCold_2000"] {
        let mut by_round: Vec<(usize, u64)> = stats
            .iter()
            // Round 0 is discarded: it draws the start nodes.
            .filter(|s| s.name == name && s.round != Some(0))
            .map(|s| {
                (
                    s.round.expect("one round per run"),
                    s.resources
                        .metrics
                        .get(lpg_bench::cache::names::FAULTS)
                        .map_or(0, |d| d.value()),
                )
            })
            .collect();
        by_round.sort_unstable();
        println!("{name}: faults by round (1 %, 10 %, 100 %): {by_round:?}");
        assert_eq!(by_round.len(), 3, "{name}: {by_round:?}");
        assert!(
            by_round[0].1 > by_round[1].1 && by_round[1].1 > by_round[2].1,
            "{name}: faults at 1 % > 10 % > 100 %: {by_round:?}"
        );
    }
}

/// Report audit (rmp #192): the cache-use verdict says whether the pages
/// were worth keeping, names its rule and figures, and is unavailable with
/// its reason when an input is missing.
#[test]
fn cache_use_names_its_rule_and_figures() {
    let t = Thresholds::default();
    let with = |hits, faults, evictions, unused: Option<u64>| Counts {
        evicted_unused: unused,
        ..c(hits, faults, evictions, 0, 1 << 20)
    };
    // 1 500 of 2 000 evictions unused: rule 1, before the re-read rule.
    let d = cache_use(&with(100, 2000, 2000, Some(1500)), Some(99), &t);
    assert_eq!(d.verdict, Ok(Use::EvictedUnused));
    assert!(d.rule.contains("cache.unused.high 0.5"), "{}", d.rule);
    assert!(
        d.figures.contains("unused-eviction share 0.750"),
        "{}",
        d.figures
    );
    // Too few evictions for rule 1: the re-read share decides.
    let d = cache_use(&with(100, 50, 50, Some(50)), Some(95), &t);
    assert_eq!(d.verdict, Ok(Use::StatementOnly));
    assert!(
        d.figures.contains("hits by other statements 5"),
        "{}",
        d.figures
    );
    let d = cache_use(&with(100, 50, 50, Some(10)), Some(10), &t);
    assert_eq!(d.verdict, Ok(Use::Reused));
    assert!(d.rule.contains("< cache.hit.low 0.9"), "{}", d.rule);
    // Unavailable, each with its reason.
    let e = |d: lpg_bench::cache::Diagnosis<Use>| d.verdict.unwrap_err();
    assert!(e(cache_use(&with(0, 0, 0, Some(0)), Some(0), &t)).contains("hits + faults = 0"));
    assert!(e(cache_use(&with(10, 5, 5, None), Some(1), &t)).contains("evicted_unused"));
    assert!(e(cache_use(&with(0, 5, 0, Some(0)), Some(0), &t)).contains("no hit"));
    assert!(e(cache_use(&with(10, 5, 0, Some(0)), None, &t)).contains("rereads_same_statement"));
}

/// rmp #229 AC 2: a projection whose trees are larger than a quarter of a
/// 16 MiB pool cycles a bulk-read ring; the report counts those frames as
/// ring reuses, apart from evictions, so the task is neither `thrashing`
/// nor `evicted unused`; at 256 MiB the same trees are read through the
/// pool and the second call faults far less than the first.
#[test]
fn ring_reuses_are_reported_apart_from_evictions() {
    let work = Scratch::disk("b229-ring");
    let text = support::synthetic(100_000, 1_000_000)
        + "CreateDatabase\nBulkImport\nCloseDatabase\n\
           SetProp(memory.cap, cap:16M:256M)\n\
           { \"Caps\"\n  OpenDatabase\n  OpenSession\n  \
           { \"Project\" AlgorithmProject(083, nodeLabels=N, concurrency=1) } : 2\n  \
           CloseSession\n  CloseDatabase\n  NewRound\n} : 2\n";
    let mut b = Benchmark::from_text(
        &text,
        &[],
        &Registry::builtin(),
        support::opts_in(1, work.path()),
    )
    .unwrap();
    b.execute().unwrap();
    let report = b
        .run_data()
        .reports()
        .into_iter()
        .find(|r| r["type"] == "cache")
        .expect("a cache report");
    let rows = report["tasks"].as_array().unwrap();
    let row = rows
        .iter()
        .find(|r| r["task"] == "Project_2")
        .unwrap_or_else(|| panic!("{report:#}"));
    println!("{row:#}");
    assert!(
        row["ring_reuses"].as_u64().unwrap() > 1000,
        "the small pool's scans cycle their rings: {row}"
    );
    assert_ne!(row["verdict"], "thrashing", "{row}");
    assert_ne!(row["cache_use"], "evicted unused", "{row}");
    // Per round: at 16 MiB both calls fault every page (ring); at 256 MiB
    // the first call loads the trees into the pool and the second hits
    // them, so the round faults about half as much.
    let stats = b.run_data().points().task_stats();
    let mut faults: Vec<(usize, u64)> = stats
        .iter()
        .filter(|s| s.name == "Project_2")
        .map(|s| {
            (
                s.round.expect("one round per run"),
                s.resources
                    .metrics
                    .get(lpg_bench::cache::names::FAULTS)
                    .map_or(0, |d| d.value()),
            )
        })
        .collect();
    faults.sort_unstable();
    println!("faults by round (16 MiB, 256 MiB): {faults:?}");
    assert_eq!(faults.len(), 2, "{faults:?}");
    assert!(
        faults[1].1 * 10 < faults[0].1 * 6,
        "the second call at 256 MiB hits the pool: {faults:?}"
    );
}
