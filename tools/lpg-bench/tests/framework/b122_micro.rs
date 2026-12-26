//! rmp #122: every component micro-benchmark runs with its result check
//! (small sizes), the ported L1–L5 and IS1–IS7 checks pass, a
//! sub-microsecond operation is batched with its batch size and the probe
//! cost shown, and the `bench` feature adds no dependency to lpg.

use lpg_bench::Benchmark;
use lpg_bench::stats::Outcome;
use lpg_bench::task::Registry;

use crate::support::{self, Scratch};

/// Runs `Micro(<spec>)` once per line of `specs` (each `{ "name" Micro(…) }
/// : 2` with `RepMicro`); returns the benchmark.
fn micro(name: &str, specs: &[&str]) -> Benchmark {
    micro_in(Scratch::ram(name), name, specs)
}

/// As [`micro`] with the work directory `work`.
fn micro_in(work: Scratch, name: &str, specs: &[&str]) -> Benchmark {
    let mut text = String::from("print.props=false\nlog.step=0\nwarmup.sec=0\nwarm.skip=0\n");
    for (i, s) in specs.iter().enumerate() {
        text.push_str(&format!("{{ \"m{i}\" Micro({s}) }} : 2\n"));
    }
    text.push_str("RepMicro\n");
    let mut b = Benchmark::from_text(
        &text,
        &[],
        &Registry::builtin(),
        support::opts_in(1, work.path()),
    )
    .unwrap_or_else(|e| panic!("{name}: {e}"));
    b.execute().unwrap_or_else(|e| panic!("{name}: {e}"));
    let bad: Vec<String> = b
        .run_data()
        .points()
        .task_stats()
        .into_iter()
        .filter(|s| s.outcome != Outcome::Ok || (s.name.starts_with("Micro(") && s.records == 0))
        .map(|s| format!("{}: {:?} records {}", s.name, s.outcome, s.records))
        .collect();
    assert!(bad.is_empty(), "{name}: {bad:#?}");
    let micros = b
        .run_data()
        .points()
        .task_stats()
        .into_iter()
        .filter(|s| s.name.starts_with("Micro("))
        .count();
    assert_eq!(micros, 2 * specs.len(), "{name}");
    drop(work);
    b
}

#[test]
fn btree() {
    let g = "nodes:2000 edges:8000 build_cap_mib:64";
    micro(
        "m-btree",
        &[
            &format!("btree.build {g} batch:1"),
            &format!("btree.insert {g} batch:100"),
            &format!("btree.seek {g} batch:100"),
            &format!("btree.scan {g} batch:10"),
            &format!("btree.leaf_search {g} batch:100"),
            &format!("btree.leaf_decode {g} batch:10"),
            &format!("btree.leaf_encode {g} batch:10"),
        ],
    );
}

#[test]
fn pool() {
    micro(
        "m-pool",
        &[
            "pool.hit pages:512 batch:1000",
            "pool.miss pages:512 batch:100",
            "pool.miss pages:512 order:random os:cached batch:100",
            "pool.evict pages:512 batch:100",
            "pool.random pages:512 dist:zipf batch:100",
            "pool.cleaner pages:512 batch:1",
            "pool.floor pages:512 batch:100",
            "pool.threads pages:512 threads:2 batch:100",
        ],
    );
}

#[test]
fn wal() {
    micro(
        "m-wal",
        &[
            "wal.append batch:100",
            "wal.fpi batch:10",
            "wal.commit batch:10",
            // The repeated-change check counts frames: a one-leaf commit
            // is one 8 KiB frame with or without a full-page image, so a
            // byte floor of one page failed every run (long-run step 2).
            "wal.commit fpi:repeat keys:2000 batch:10",
            "wal.group_commit threads:2 batch:10",
            "wal.checkpoint leaves:16 batch:1",
            // 256 × 17 keys make fewer than 256 leaves at `b7d8748`: the
            // check counts the leaves built, not keys / 17 (long-run step
            // 2); at 16 the root and directory pages hid the shortfall.
            "wal.checkpoint leaves:256 batch:1",
            "wal.checkpoint_trigger commits:200 batch:1",
            "wal.recovery mib:1 os:warm batch:1",
        ],
    );
}

/// rmp #22: the latch alone, the TS-05 estimate and the extents.
#[test]
fn latch_and_space() {
    micro(
        "m-space",
        &[
            "latch.read batch:1000",
            "latch.read threads:2 on:own batch:1000",
            "space.estimate entries:50 batch:20",
            "space.extent mib:1 batch:2",
        ],
    );
}

#[test]
fn codec_spill_sort_obs() {
    micro(
        "m-codec",
        &[
            "value.encode batch:1000",
            "value.decode batch:1000",
            "value.key batch:1000",
            "mvcc.visible keys:500 batch:100",
            "spill.spool limit:65536 batch:1000",
            "spill.map limit:65536 batch:1000",
            "sort.external memory_mib:4 cap_mib:64 batch:1",
            "bulk.build memory_mib:4 cap_mib:64 batch:1",
            "obs.counter batch:10000",
        ],
    );
}

#[test]
fn gql() {
    micro(
        "m-gql",
        &[
            "gql.parse batch:100",
            "gql.bind batch:100",
            "gql.plan batch:100",
            "gql.call batch:1",
        ],
    );
}

#[test]
fn storage_files_maintenance() {
    // I/O and file-system figures, and 1 GiB databases (backup, restore,
    // migrate take whole GiB): on persistent storage, where the files are
    // not charged to the test's memory cap as tmpfs pages are.
    micro_in(
        Scratch::disk("m-ops"),
        "m-ops",
        &[
            "storage.read pages:256 batch:100",
            "storage.write_sync batch:10",
            "files.create batch:1",
            "files.open batch:1",
            "files.grow batch:4",
            "backup gib:1 batch:1",
            "restore gib:1 batch:1",
            "migrate gib:1 batch:1",
        ],
    );
}

/// The ported `src/lab` micro workloads L1–L5 and IS1–IS7 pass their
/// original result checks (each batch checked again after it).
#[test]
fn layout_and_snb_short_checks() {
    let mut specs: Vec<String> = Vec::new();
    for c in ["L1", "L2", "L3", "L4"] {
        for s in ["hub", "low"] {
            specs.push(format!("query.layout case:{c} start:{s} batch:5"));
        }
    }
    specs.push("query.layout_insert batch:5".to_owned());
    for i in 1..=7 {
        specs.push(format!("query.snb_short case:IS{i} batch:5"));
    }
    let refs: Vec<&str> = specs.iter().map(String::as_str).collect();
    micro("m-queries", &refs);
}

/// rmp #524: projection, filter and `LIMIT` over a list give the rows of the
/// reference, below, at and above the size of a batch of the executor.
#[test]
fn the_row_path_checks_its_rows() {
    let mut specs: Vec<String> = Vec::new();
    for case in [
        "project",
        "filter",
        "filter_project",
        "limit",
        "filter_limit",
    ] {
        for rows in [100, 1_024, 2_500] {
            specs.push(format!("query.rows case:{case} rows:{rows} batch:3"));
        }
    }
    let refs: Vec<&str> = specs.iter().map(String::as_str).collect();
    micro("m-rows", &refs);
}

/// A sub-microsecond operation is measured in batches; `RepMicro` shows
/// the batch size and the probe cost share.
#[test]
fn sub_microsecond_operation_is_batched() {
    let b = micro("m-batch", &["obs.counter batch:100000"]);
    let stats = b.run_data().points().task_stats();
    let rows = lpg_bench::micro::report::compute(&stats);
    let row = rows
        .iter()
        .find(|r| r.name.contains("obs.counter"))
        .unwrap_or_else(|| panic!("{rows:?}"));
    assert_eq!(row.ops, (100_000, 100_000), "the batch size");
    let c = b.run_data().calibration();
    let text = lpg_bench::micro::report::render(&rows, c.empty_interval_ns, &c.alloc_overhead);
    println!("{text}");
    assert!(text.contains("100000"), "{text}");
    assert!(text.contains("probe"), "{text}");
    let per_op_ns = row.ns_per_op.mean;
    assert!(
        per_op_ns < 1_000.0,
        "obs.counter is sub-microsecond: {per_op_ns} ns/op"
    );
    let s = stats
        .iter()
        .find(|s| s.name.starts_with("Micro(obs.counter"))
        .unwrap();
    assert_eq!(s.records, 100_000, "records = operations");
    assert!(
        !s.needs_batching,
        "the batch makes the run longer than 100 probe intervals"
    );
}

/// `cargo tree -e normal` of lpg is equal with and without `bench`.
#[test]
fn bench_feature_adds_no_dependency() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    let tree = |features: &[&str]| {
        let out = std::process::Command::new("cargo")
            .args(["tree", "-e", "normal", "--offline", "--manifest-path"])
            .arg(&manifest)
            .args(features)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let without = tree(&[]);
    let with = tree(&["--features", "bench"]);
    assert!(without.lines().count() > 10);
    assert_eq!(without, with);
}

/// The `page_cache.*` counter of a run, 0 when absent.
fn counter(s: &lpg_bench::stats::TaskStats, name: &str) -> u64 {
    s.resources.metrics.get(name).map_or(0, |d| d.value())
}

/// rmp #122 FINDING (long-run step 2): every `Micro(...)` row showed 0 hits
/// and 0 faults, because lpg publishes its pool counters only at
/// checkpoints and nothing published a micro-benchmark's engines inside
/// the measured window. Each run's counters are now its own: a `pool.miss`
/// batch of 100 fetches faults exactly 100 times in every run (its own
/// check), a `btree.seek` batch reads the pool, and both get a cache
/// verdict.
#[test]
fn micro_runs_publish_their_pool_counters_inside_the_window() {
    let b = micro(
        "m-publish",
        &[
            "pool.miss pages:512 batch:100",
            "btree.seek nodes:2000 edges:8000 build_cap_mib:64 batch:100",
        ],
    );
    let t = lpg_bench::cache::Thresholds::default();
    let stats = b.run_data().points().task_stats();
    let miss: Vec<_> = stats
        .iter()
        .filter(|s| s.name.starts_with("Micro(pool.miss"))
        .collect();
    assert_eq!(miss.len(), 2);
    for s in miss {
        assert_eq!(
            counter(s, lpg_bench::cache::names::FAULTS),
            100,
            "one fault per fetch, inside the run: {:?}",
            s.resources.metrics
        );
        let d = lpg_bench::cache::diagnose_stats(s, &t);
        assert!(d.verdict.is_ok(), "a verdict, not n/a: {d:?}");
    }
    let seek: Vec<_> = stats
        .iter()
        .filter(|s| s.name.starts_with("Micro(btree.seek"))
        .collect();
    assert_eq!(seek.len(), 2);
    for s in seek {
        let requests =
            counter(s, lpg_bench::cache::names::HITS) + counter(s, lpg_bench::cache::names::FAULTS);
        assert!(
            requests >= 100,
            "100 seeks read the pool at least once each: {:?}",
            s.resources.metrics
        );
        let d = lpg_bench::cache::diagnose_stats(s, &t);
        assert!(d.verdict.is_ok(), "a verdict, not n/a: {d:?}");
    }
}

/// rmp #122 FINDING (long-run step 2): a finished micro task kept its
/// database and pool until the run ended (11 databases at once in
/// `algs/micro/btree.alg`). Once its sequence ends, its directory is gone
/// before the next task runs.
#[test]
fn a_micro_task_releases_its_state_when_its_sequence_ends() {
    let work = Scratch::ram("m-release");
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut reg = Registry::builtin();
    let s2 = std::sync::Arc::clone(&seen);
    reg.register("MicroDirs", move |_| {
        #[derive(Clone)]
        struct MicroDirs(std::sync::Arc<std::sync::Mutex<Vec<usize>>>);
        impl lpg_bench::task::PerfTask for MicroDirs {
            fn do_logic(
                &mut self,
                ctx: &mut lpg_bench::task::TaskCtx<'_>,
            ) -> Result<u64, lpg_bench::task::TaskError> {
                let dir = ctx.run.work_dir().expect("a work directory");
                let n = std::fs::read_dir(dir)
                    .unwrap()
                    .filter(|e| {
                        e.as_ref()
                            .is_ok_and(|e| e.file_name().to_string_lossy().starts_with("micro-"))
                    })
                    .count();
                self.0.lock().unwrap().push(n);
                Ok(1)
            }
            fn clone_task(&self) -> Box<dyn lpg_bench::task::PerfTask> {
                Box::new(self.clone())
            }
        }
        Ok(Box::new(MicroDirs(std::sync::Arc::clone(&s2))) as Box<dyn lpg_bench::task::PerfTask>)
    });
    let text = "print.props=false\nlog.step=0\n\
                { \"a\" Micro(pool.hit pages:64 batch:10) MicroDirs } : 2\n\
                MicroDirs\n\
                { \"b\" Micro(pool.hit pages:64 batch:10) } : 2\n\
                MicroDirs\n";
    let mut b = Benchmark::from_text(text, &[], &reg, support::opts_in(1, work.path())).unwrap();
    b.execute().unwrap();
    assert!(
        b.run_data()
            .points()
            .task_stats()
            .iter()
            .all(|s| s.outcome == Outcome::Ok),
        "every run ok"
    );
    assert_eq!(
        *seen.lock().unwrap(),
        vec![1, 1, 0, 0],
        "one directory while `a` runs, none once each sequence ended"
    );
}

/// rmp #599: the components of full GQL support, each against a result
/// computed without lpg.
#[test]
fn numeric_types() {
    let types = [
        "int64", "int256", "decimal", "float64", "float128", "float256",
    ];
    let mut specs: Vec<String> = Vec::new();
    for t in types {
        for op in ["add", "sub", "mul", "div"] {
            specs.push(format!("numeric.arith op:{op} type:{t} batch:2000"));
        }
        specs.push(format!("numeric.less type:{t} batch:2000"));
        for to in ["string", "number"] {
            specs.push(format!("numeric.cast to:{to} type:{t} batch:2000"));
        }
        specs.push(format!("numeric.typed type:{t} batch:2000"));
    }
    for op in ["encode", "decode", "key"] {
        for kind in &types[1..3] {
            specs.push(format!("value.{op} kind:{kind} batch:1000"));
        }
        for kind in &types[4..] {
            specs.push(format!("value.{op} kind:{kind} batch:1000"));
        }
    }
    let refs: Vec<&str> = specs.iter().map(String::as_str).collect();
    micro("m-numeric", &refs);
}

#[test]
fn path_modes_and_adjacency() {
    let mut specs: Vec<String> = Vec::new();
    for mode in ["walk", "trail", "simple", "acyclic"] {
        specs.push(format!(
            "path.match shape:chain nodes:300 mode:{mode} batch:2"
        ));
        specs.push(format!(
            "path.match shape:dense nodes:5 depth:5 mode:{mode} batch:2"
        ));
    }
    for mix in ["directed", "undirected", "mixed"] {
        specs.push(format!(
            "btree.adjacency mix:{mix} nodes:2000 edges:8000 build_cap_mib:64 batch:100"
        ));
    }
    let refs: Vec<&str> = specs.iter().map(String::as_str).collect();
    micro("m-path", &refs);
}

#[test]
fn front_end_of_every_gql_area() {
    let mut specs: Vec<String> = Vec::new();
    for area in [
        "paths",
        "aggregation",
        "composition",
        "expressions",
        "types",
        "frontend",
        "catalog",
    ] {
        for step in ["parse", "bind", "plan"] {
            if (step, area) != ("plan", "catalog") {
                specs.push(format!("gql.{step} query:{area} batch:20"));
            }
        }
    }
    let refs: Vec<&str> = specs.iter().map(String::as_str).collect();
    micro("m-areas", &refs);
}

/// rmp #599: `planted.wrong=true` on a micro-benchmark fails the run at the
/// check of its result.
#[test]
fn a_planted_wrong_result_fails_the_run() {
    let work = Scratch::ram("m-planted");
    for spec in [
        "numeric.arith op:mul type:int256 batch:100",
        "path.match shape:chain nodes:10 mode:trail batch:2",
        "btree.adjacency mix:mixed nodes:200 edges:800 build_cap_mib:64 batch:100",
        "gql.bind query:catalog batch:2",
        "bolt.encode kind:int256 batch:100",
        "value.key kind:decimal batch:100",
    ] {
        let text = format!(
            "print.props=false\nlog.step=0\nwarmup.sec=0\nwarm.skip=0\n\
             planted.task=Micro({spec})\nplanted.wrong=true\nMicro({spec})\n"
        );
        let mut b = Benchmark::from_text(
            &text,
            &[],
            &Registry::builtin(),
            support::opts_in(1, work.path()),
        )
        .unwrap();
        let e = b.execute().expect_err(spec).to_string();
        assert!(e.contains("expected"), "{spec}: {e}");
    }
}
