//! rmp #241, FR-ALG-008: `readConcurrency` bounds the projection build,
//! `concurrency` the computation.
//!
//! * The projection's arrays, and the rows of PageRank and WCC, are the
//!   same at `readConcurrency` 1, 2, 4 and 16 with `concurrency` 1 and 4,
//!   in a transaction that has not written (parallel snapshot scans) and
//!   in one that wrote to the node tree (its records mapped by pool
//!   tasks, [`super::projection`] `ordered`).
//! * The build worker probe ([`super::projection::probe`]) sees at most
//!   `readConcurrency` workers per parallel part (at most the pool's
//!   threads), one or none at 1, and more than one at 4 with
//!   `concurrency` 1 when the pool has more than one thread.
//! * `readConcurrency` defaults to 4 through `CALL` and the Rust API;
//!   invalid values fail as `concurrency`'s do (22N11 below 1); the GDS
//!   functions take no `readConcurrency`.
//! * Under a transaction memory limit too small for the buffers of 4
//!   build workers,
//!   the build runs with fewer and the rows are the same.
//! * A build creates no OS thread: its tasks run on the process-wide
//!   pool.
//!
//! The graph is drawn from the test seed (`LPG_TEST_SEED`); its data lives
//! under `GRAPH_DIR` (CLAUDE.md).

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::mem::Mem;
use super::projection::{self, Any, Arrays, Orientation, Spec};
use crate::error::Error;
use crate::proc::{Parameter, ReadContext, ReadProcedure, Rows, Signature};
use crate::test_support::algo::{AllowAll, drain, param, record, rows};
use crate::test_support::{OWNER, graph_dir, no_flush};
use crate::types::Value;
use crate::{Database, Options, Parameters, Session, TransactionOptions};

/// A read-only procedure that builds the projection of `spec` at the
/// `readConcurrency` of its argument in the caller's transaction.
struct BuildProbe {
    spec: Spec,
    out: Mutex<Vec<Arrays>>,
    /// Whether the builds write every array to its file (the engine's
    /// `free_off`).
    disk: std::sync::atomic::AtomicBool,
}

impl ReadProcedure for BuildProbe {
    fn call(&self, cx: &mut ReadContext<'_>, args: &[Value]) -> Result<Rows, Error> {
        let Value::Int(c) = args[0] else {
            panic!("an integer readConcurrency");
        };
        let g = cx.st.graphs[cx.graph];
        let mut mem = Mem::new(cx.tx, cx.st);
        let disk = self.disk.load(std::sync::atomic::Ordering::Relaxed);
        let core = mem.tx.engine().core_arc();
        core.free_off
            .store(disk, std::sync::atomic::Ordering::Relaxed);
        let built = projection::build(&mut mem, &g, &self.spec, Orientation::Natural, c as usize);
        core.free_off
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let built = built?;
        let Any::Small(p) = built else {
            panic!("a small projection");
        };
        self.out.lock().unwrap().push(Arrays::of(&p));
        Ok(Box::new(std::iter::empty()))
    }
}

fn current<F: std::future::Future<Output = ()>>(f: F) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a runtime")
        .block_on(f);
}

async fn new_db(cap: u64) -> (tempfile::TempDir, Database, Session) {
    let dir = graph_dir();
    let db = Database::create(
        dir.path(),
        no_flush(),
        cap,
        OWNER,
        Options::new(Arc::new(AllowAll)),
    )
    .await
    .expect("create");
    let s = db.session(OWNER, None, None).await.expect("session");
    (dir, db, s)
}

/// The database key of the probes: its location.
fn key(db: &Database) -> String {
    db.engine_handle().core().location.display().to_string()
}

/// A graph drawn from `r`: `pairs` pairs of `:A` nodes (`k`, `w`) with
/// an edge each way (`cap`), a hub with edges to some of them, random
/// extra edges and `:B` nodes the label filter drops. 3 000 pairs give the
/// node, adjacency and edge trees inner roots, so the scans cut ranges
/// (`tests_parscan`).
async fn graph(r: &mut ChaCha8Rng, s: &Session) {
    let pairs: i64 = r.random_range(3000..3600);
    let xs = Value::List(
        (0..pairs)
            .map(|k| {
                record(&[
                    ("k", Value::Int(k)),
                    ("c", Value::Int(r.random_range(0..9))),
                ])
            })
            .collect::<Vec<_>>()
            .into(),
    );
    rows(
        s,
        "FOR x IN $xs INSERT (a:A {k: x.k, w: x.k * 2})-[:R {cap: x.c}]->(b:A {k: x.k + 100000}), \
         (b)-[:R {cap: 1}]->(a)",
        param("xs", xs),
    )
    .await
    .unwrap();
    let hub: i64 = r.random_range(500..2000);
    rows(
        s,
        "MATCH (h:A {k: 0}), (x:A) WHERE x.k < $n INSERT (h)-[:R {cap: 2}]->(x)",
        param("n", Value::Int(hub)),
    )
    .await
    .unwrap();
    let extra = Value::List(
        (0..r.random_range(200..800))
            .map(|_| {
                record(&[
                    ("a", Value::Int(r.random_range(0..pairs))),
                    ("b", Value::Int(r.random_range(0..pairs))),
                ])
            })
            .collect::<Vec<_>>()
            .into(),
    );
    rows(
        s,
        "FOR e IN $es MATCH (a:A {k: e.a}), (b:A {k: e.b}) INSERT (a)-[:R {cap: 3}]->(b)",
        param("es", extra),
    )
    .await
    .unwrap();
    let bs = Value::List((0..500).map(Value::Int).collect::<Vec<_>>().into());
    rows(s, "FOR k IN $ks INSERT (:B {k: k})", param("ks", bs))
        .await
        .unwrap();
}

fn spec() -> Spec {
    Spec {
        labels: Some(vec!["A".into()]),
        types: Some(vec!["R".into()]),
        edge_props: vec!["cap".into()],
        node_props: vec!["w".into()],
        ..Spec::default()
    }
}

fn register(db: &Database) -> Arc<BuildProbe> {
    let p = Arc::new(BuildProbe {
        spec: spec(),
        out: Mutex::new(Vec::new()),
        disk: std::sync::atomic::AtomicBool::new(false),
    });
    db.register_procedure(
        Signature::new("build_probe", vec![Parameter::new("c")], &[]),
        p.clone(),
    )
    .unwrap();
    p
}

/// The configuration of a PageRank or WCC call on the `:A` nodes.
fn config(pairs: &[(&str, Value)]) -> Value {
    let mut all = vec![
        ("nodeLabels", Value::List(vec![Value::string("A")].into())),
        (
            "relationshipTypes",
            Value::List(vec![Value::string("R")].into()),
        ),
    ];
    all.extend(pairs.iter().cloned());
    record(&all)
}

/// The rows of `proc` with `cfg`, and what the build probe saw.
async fn call(
    s: &Session,
    k: &str,
    proc: &str,
    cfg: Value,
) -> (Vec<Vec<Value>>, projection::probe::Build) {
    projection::probe::take(k);
    let out = rows(s, &format!("CALL {proc}($c)"), param("c", cfg))
        .await
        .unwrap_or_else(|e| panic!("{proc}: {e}"));
    (out, projection::probe::take(k).expect("a build"))
}

crate::test_support::lpg_test! {
    /// The arrays and the rows are the same at every `readConcurrency`
    /// and `concurrency`; the probe sees the workers FR-ALG-008 allows.
    fn arrays_and_rows_equal_at_every_read_concurrency(ctx) {
        current(async {
            let (_d, db, s) = new_db(64 << 20).await;
            graph(&mut ctx.stream("graph"), &s).await;
            let probe = register(&db);
            let k = key(&db);
            // Builds in transactions that wrote nothing.
            for c in [1, 2, 4, 16] {
                rows(&s, "CALL build_probe($c)", param("c", Value::Int(c)))
                    .await
                    .unwrap();
            }
            // Builds in a transaction that wrote to the node tree: its
            // records are read through the cursor and mapped by tasks.
            let t = s.begin(TransactionOptions::default()).await.unwrap();
            drain(t.execute("INSERT (:A {k: -1, w: 7})", Parameters::new()).await.unwrap())
                .await
                .unwrap();
            for c in [1, 2, 4, 16] {
                drain(
                    t.execute("CALL build_probe($c)", param("c", Value::Int(c)))
                        .await
                        .unwrap(),
                )
                .await
                .unwrap();
            }
            t.rollback().await.unwrap();
            let out = std::mem::take(&mut *probe.out.lock().unwrap());
            assert_eq!(out.len(), 8);
            for (i, a) in out[1..4].iter().enumerate() {
                assert_eq!(*a, out[0], "readConcurrency {}", [2, 4, 16][i]);
            }
            for (i, a) in out[5..].iter().enumerate() {
                assert_eq!(*a, out[4], "wrote: readConcurrency {}", [2, 4, 16][i]);
            }
            assert_eq!(out[4].ids.len(), out[0].ids.len() + 1, "the new node is seen");

            for proc in ["gds.pageRank.stream", "gds.wcc.stream"] {
                let mut first = None;
                for c in [1i64, 4] {
                    for rc in [1i64, 2, 4, 16] {
                        let cfg = config(&[
                            ("concurrency", Value::Int(c)),
                            ("readConcurrency", Value::Int(rc)),
                        ]);
                        let (got, b) = call(&s, &k, proc, cfg).await;
                        let want = first.get_or_insert_with(|| got.clone());
                        assert!(*want == got, "{proc}: concurrency {c}, readConcurrency {rc}");
                        assert_eq!(b.requested, rc as usize);
                        let cap = crate::workers::cap(rc as usize);
                        assert!(b.workers <= cap, "{proc} rc {rc}: {b:?}, cap {cap}");
                        // FR-ALG-008, rmp #241 DECISION 2231: at most
                        // `cap` build tasks at once across all stages.
                        assert!(b.peak <= cap, "{proc} rc {rc}: {b:?}, cap {cap}");
                        if rc == 1 {
                            assert_eq!(b.peak, 0, "{proc} rc 1 starts no task: {b:?}");
                        }
                        if rc == 1 {
                            assert!(b.workers <= 1, "{proc} rc 1: {b:?}");
                        } else if cap > 1 {
                            assert!(b.workers > 1, "{proc} c {c} rc {rc}: {b:?}");
                        }
                    }
                }
            }
            db.close().await.unwrap();
        });
    }
}

crate::test_support::lpg_test! {
    /// `readConcurrency` defaults to 4 through `CALL` and the Rust API,
    /// takes a given value through both, and shows in the `configuration`
    /// column of a write mode.
    fn read_concurrency_defaults_to_4_through_call_and_the_api(ctx) {
        let _ = ctx;
        current(async {
            let (_d, db, s) = new_db(64 << 20).await;
            rows(&s, "INSERT (a:A {k: 1})-[:R]->(b:A {k: 2})", Parameters::new())
                .await
                .unwrap();
            let k = key(&db);
            let api = |cfg: Option<Value>| {
                let (s, k) = (&s, &k);
                async move {
                    let mut ps = Parameters::new();
                    if let Some(c) = cfg {
                        ps.insert("configuration".to_string(), c);
                    }
                    projection::probe::take(k);
                    drain(s.run_algorithm("gds.pageRank.stream", ps).await.unwrap())
                        .await
                        .unwrap();
                    projection::probe::take(k).expect("a build").requested
                }
            };
            assert_eq!(api(None).await, 4, "the API, no configuration");
            assert_eq!(api(Some(record(&[]))).await, 4, "the API, an empty record");
            let two = record(&[("readConcurrency", Value::Int(2))]);
            assert_eq!(api(Some(two.clone())).await, 2);
            for (cfg, want) in [(record(&[]), 4), (two, 2)] {
                let (_, b) = call(&s, &k, "gds.pageRank.stream", cfg).await;
                assert_eq!(b.requested, want, "CALL");
            }
            // The configuration column of a write mode.
            let r = rows(
                &s,
                "CALL gds.pageRank.write($c)",
                param("c", record(&[("writeProperty", Value::string("pr"))])),
            )
            .await
            .unwrap();
            let shown = r[0]
                .iter()
                .find_map(|v| match v {
                    Value::Record(f) => f
                        .iter()
                        .find(|(n, _)| &**n == "readConcurrency")
                        .map(|(_, v)| v.clone()),
                    _ => None,
                })
                .expect("a configuration with readConcurrency");
            assert_eq!(shown, Value::Int(4));
            db.close().await.unwrap();
        });
    }
}

crate::test_support::lpg_test! {
    /// An invalid `readConcurrency` fails as the same `concurrency` value
    /// does, through `CALL` and the Rust API: 22N11 below 1.
    fn invalid_read_concurrency_fails_as_concurrency_does(ctx) {
        let _ = ctx;
        current(async {
            let (_d, db, s) = new_db(64 << 20).await;
            rows(&s, "INSERT (:A)-[:R]->(:A)", Parameters::new()).await.unwrap();
            let by_call = |key: &'static str, v: Value| {
                let s = &s;
                async move {
                    rows(s, "CALL gds.wcc.stream($c)", param("c", record(&[(key, v)])))
                        .await
                        .expect_err("refused")
                        .code()
                }
            };
            let by_api = |key: &'static str, v: Value| {
                let s = &s;
                async move {
                    let mut ps = Parameters::new();
                    ps.insert("configuration".to_string(), record(&[(key, v)]));
                    match s.run_algorithm("gds.wcc.stream", ps).await {
                        Err(e) => e.code(),
                        Ok(st) => drain(st).await.expect_err("refused").code(),
                    }
                }
            };
            for v in [
                Value::Int(0),
                Value::Int(-1),
                Value::Int(i64::MIN),
                Value::Float(2.5),
                Value::Float(4.0),
                Value::string("4"),
                Value::Bool(true),
            ] {
                let rc = by_call("readConcurrency", v.clone()).await;
                assert_eq!(rc, by_call("concurrency", v.clone()).await, "CALL {v:?}");
                assert_eq!(by_api("readConcurrency", v.clone()).await, rc, "API {v:?}");
                if matches!(v, Value::Int(_)) {
                    assert_eq!(rc, "22N11", "{v:?}");
                }
            }
            db.close().await.unwrap();
        });
    }
}

crate::test_support::lpg_test! {
    /// The GDS functions ALG-107 and ALG-112 to ALG-117 take no
    /// `readConcurrency`: no parameter of that name, a Rust API call
    /// that passes it fails with 22N11, and a link-prediction `config`
    /// record that holds it fails with 22N11.
    fn functions_take_no_read_concurrency(ctx) {
        let _ = ctx;
        current(async {
            let (_d, db, s) = new_db(64 << 20).await;
            rows(&s, "INSERT (:A)-[:R]->(:A)", Parameters::new())
                .await
                .unwrap();
            let names: BTreeSet<String> = super::functions::routines()
                .into_iter()
                .map(|r| {
                    assert!(
                        r.sig.params.iter().all(|p| p.name != "readConcurrency"),
                        "{}",
                        r.sig.name
                    );
                    r.sig.name.clone()
                })
                .collect();
            assert_eq!(names.len(), 12);
            for name in &names {
                let mut ps = Parameters::new();
                ps.insert("readConcurrency".to_string(), Value::Int(4));
                let e = s.run_algorithm(name, ps).await.expect_err("refused");
                assert_eq!(e.code(), "22N11", "{name}: {e}");
            }
            let link = rows(
                &s,
                "MATCH (a:A)-[:R]->(b:A) CALL gds.linkprediction.commonNeighbors(a, b, $c) \
                 YIELD score RETURN score",
                param("c", record(&[("readConcurrency", Value::Int(4))])),
            )
            .await
            .expect_err("refused");
            assert_eq!(link.code(), "22N11", "{link}");
            db.close().await.unwrap();
        });
    }
}

crate::test_support::lpg_test! {
    /// Under a transaction memory limit too small for the buffers of 4
    /// build workers, the build runs with fewer, and the rows equal those
    /// without a limit (FR-ALG-008): limits from 16 MiB down are tried
    /// until one lowers the workers; every run that succeeds gives the
    /// same rows. A run the limit refuses fails with 51N73.
    fn a_tight_memory_limit_lowers_the_build_workers_with_equal_rows(ctx) {
        current(async {
            let (_d, db, s) = new_db(64 << 20).await;
            graph(&mut ctx.stream("graph"), &s).await;
            let k = key(&db);
            let cfg = config(&[("concurrency", Value::Int(1))]);
            let (want, b) = call(&s, &k, "gds.pageRank.stream", cfg.clone()).await;
            let cap4 = crate::workers::cap(4);
            assert_eq!((b.requested, b.scans), (4, cap4), "no limit: {b:?}");
            let mut lowered = None;
            for limit in [16u64 << 20, 8 << 20, 4 << 20, 3 << 20, 2 << 20, 3 << 19, 1 << 20, 3 << 18, 1 << 19] {
                let mut l = s.limits();
                l.memory = Some(limit);
                s.set_limits(l);
                projection::probe::take(&k);
                let got = rows(&s, "CALL gds.pageRank.stream($c)", param("c", cfg.clone())).await;
                let b = projection::probe::take(&k);
                match got {
                    Err(e) => {
                        assert_eq!(e.code(), "51N73", "limit {limit}: {e}");
                        eprintln!("limit {limit}: {e}");
                    }
                    Ok(got) => {
                        let b = b.expect("a build");
                        eprintln!("limit {limit}: {b:?}");
                        assert!(want == got, "limit {limit}: the rows without a limit");
                        if b.scans < cap4 {
                            lowered = Some((limit, b.scans));
                            break;
                        }
                    }
                }
            }
            let mut l = s.limits();
            l.memory = None;
            s.set_limits(l);
            if cap4 > 1 {
                let (limit, w) = lowered.expect("a limit that lowers the workers");
                assert!(w < cap4, "limit {limit}: {w} workers");
            }
            db.close().await.unwrap();
        });
    }
}

crate::test_support::lpg_test! {
    /// A build creates no OS thread: after a first build (the pool
    /// exists), builds at `readConcurrency` 16 that scan, sort in parts
    /// and merge ahead leave the process's threads unchanged, and no new
    /// thread is seen while they run (sampled every 100 µs).
    fn a_build_creates_no_thread(ctx) {
        // One blocking thread for the statements, so that a thread the
        // runtime would add for a statement is not counted as the build's.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .max_blocking_threads(1)
            .build()
            .expect("a runtime");
        rt.block_on(async {
            let (_d, db, s) = new_db(64 << 20).await;
            graph(&mut ctx.stream("graph"), &s).await;
            let k = key(&db);
            let cfg = config(&[("readConcurrency", Value::Int(16)), ("concurrency", Value::Int(4))]);
            // Warm up: the pool, the runtime's blocking thread.
            for _ in 0..2 {
                call(&s, &k, "gds.wcc.stream", cfg.clone()).await;
            }
            let tids = || -> BTreeSet<u32> {
                std::fs::read_dir("/proc/self/task")
                    .expect("procfs")
                    .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
                    .collect()
            };
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let seen = Arc::new(Mutex::new(BTreeSet::new()));
            let sampler = {
                let (stop, seen) = (stop.clone(), seen.clone());
                std::thread::spawn(move || {
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        seen.lock().unwrap().extend(tids());
                        std::thread::sleep(std::time::Duration::from_micros(100));
                    }
                })
            };
            std::thread::sleep(std::time::Duration::from_millis(5));
            let before = tids();
            let mut workers = 0;
            for _ in 0..4 {
                let (_, b) = call(&s, &k, "gds.wcc.stream", cfg.clone()).await;
                workers = workers.max(b.workers);
            }
            let after = tids();
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            sampler.join().unwrap();
            let name = |t: &u32| {
                std::fs::read_to_string(format!("/proc/self/task/{t}/comm"))
                    .map_or_else(|_| format!("{t} (ended)"), |c| format!("{t} {}", c.trim()))
            };
            let new: Vec<String> = seen
                .lock()
                .unwrap()
                .difference(&before)
                .map(name)
                .collect();
            let added: Vec<String> = after.difference(&before).map(name).collect();
            assert!(added.is_empty(), "threads added by the builds: {added:?}");
            assert!(new.is_empty(), "threads seen during the builds: {new:?}");
            if crate::workers::cap(16) > 1 {
                assert!(workers > 1, "the builds ran in parallel: {workers}");
            }
            db.close().await.unwrap();
        });
    }
}

/// The bytes reservations guard on `db`'s accountant (tests).
fn guarded(db: &Database) -> u64 {
    db.engine_handle().core().accountant.guarded()
}

crate::test_support::lpg_test! {
    /// rmp #240 round 2 (A8, FR-ALG-004): with memory free in the cap,
    /// the build holds its arrays in memory, writing none to a file; the
    /// arrays and the rows of PageRank are those of a build forced to
    /// disk, at `readConcurrency` 1 and 4; the memory is reserved while
    /// the projection lives and released after the statement, also when
    /// the run fails; under transaction memory limits that leave room for
    /// only part of the arrays, the arrays that do not fit go to their
    /// files part-way (and the run may fail with 51N73), the arrays and
    /// rows always equal.
    fn arrays_in_memory_equal_arrays_on_disk(ctx) {
        current(async {
            let (_d, db, s) = new_db(64 << 20).await;
            graph(&mut ctx.stream("graph"), &s).await;
            let probe = register(&db);
            let k = key(&db);
            // A first statement settles what the session keeps reserved.
            rows(&s, "CALL build_probe($c)", param("c", Value::Int(1))).await.unwrap();
            probe.out.lock().unwrap().clear();
            let base = guarded(&db);
            for disk in [false, true] {
                probe.disk.store(disk, std::sync::atomic::Ordering::Relaxed);
                for c in [1, 4] {
                    projection::probe::take(&k);
                    rows(&s, "CALL build_probe($c)", param("c", Value::Int(c)))
                        .await
                        .unwrap();
                    let b = projection::probe::take(&k).expect("a build");
                    if disk {
                        assert_eq!(b.resident, 0, "forced to disk: {b:?}");
                    } else {
                        assert!(b.resident > 0 && b.on_disk == 0, "in memory: {b:?}");
                    }
                    assert!(guarded(&db) <= base, "released after the statement: {} > {base}", guarded(&db));
                }
            }
            probe.disk.store(false, std::sync::atomic::Ordering::Relaxed);
            let out = std::mem::take(&mut *probe.out.lock().unwrap());
            assert_eq!(out.len(), 4);
            for a in &out[1..] {
                assert_eq!(*a, out[0], "the same arrays in memory and on disk");
            }
            // PageRank in memory and on disk: the default builds hold the
            // arrays; a limit below them sends some to disk.
            let cfg = config(&[("concurrency", Value::Int(4))]);
            let (want, b) = call(&s, &k, "gds.pageRank.stream", cfg.clone()).await;
            assert!(b.resident > 0, "{b:?}");
            // What the PageRank statement keeps (its plan) is settled now.
            let base = guarded(&db);
            let mut split = false;
            for limit in [4u64 << 20, 3 << 20, 2 << 20, 3 << 19, 1 << 20] {
                let mut l = s.limits();
                l.memory = Some(limit);
                s.set_limits(l);
                projection::probe::take(&k);
                let got = rows(&s, "CALL gds.pageRank.stream($c)", param("c", cfg.clone())).await;
                let b = projection::probe::take(&k);
                match got {
                    Ok(got) => {
                        let b = b.expect("a build");
                        assert!(want == got, "limit {limit}: {b:?}");
                        split |= b.resident > 0 && b.on_disk > 0;
                        eprintln!("limit {limit}: {b:?}");
                    }
                    Err(e) => assert_eq!(e.code(), "51N73", "limit {limit}: {e}"),
                }
                assert!(guarded(&db) <= base, "limit {limit}: released: {} > {base}", guarded(&db));
            }
            let mut l = s.limits();
            l.memory = None;
            s.set_limits(l);
            eprintln!("a limit split the arrays between memory and disk: {split}");
            db.close().await.unwrap();
        });
    }
}
