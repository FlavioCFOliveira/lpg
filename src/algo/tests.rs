//! Tests of the algorithm runtime and its pilot entry, PageRank (rmp #61,
//! #63; FR-ALG-002 to FR-ALG-007, FR-LIM-001, FR-LIM-007). Graph data
//! lives under `/tmp/lpgram` (CLAUDE.md); oracle outputs are committed
//! under `src/algo/testdata/expected` ([`crate::test_support::algo`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use super::config::{Config, SEED};
use super::mem::Mem;
use super::projection::{self, Any, Arrays, DiskProjection, Orientation, Spec, ram};
use super::sched::{self, Sched, probe};
use super::{AlgoMode, ENTRIES, Run, pagerank};
use crate::error::Error;
use crate::proc::{ReadContext, ReadProcedure, Rows, Signature};
use crate::test_support::algo::{
    AllowAll, Case, Fixture, Rule, check_cases, compare, determinism, drain, expected,
    expected_by_key, first_difference, param, record, rows, with,
};
use crate::test_support::{OWNER, graph_dir, no_flush};
use crate::types::Value;
use crate::{Database, Options, Parameters, Session, TransactionOptions};

/// The memory cap of these tests.
const CAP: u64 = 32 << 20;

fn current<F: std::future::Future<Output = ()>>(f: F) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a runtime")
        .block_on(f);
}

fn int(i: i64) -> Value {
    Value::Int(i)
}

fn txt(x: &str) -> Value {
    Value::string(x)
}

fn empty() -> Value {
    record(&[])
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

async fn exec(s: &Session, gql: &str) {
    rows(s, gql, Parameters::new())
        .await
        .unwrap_or_else(|e| panic!("{gql}: {e}"));
}

fn probe_key(db: &Database) -> String {
    db.engine_handle().core().location.display().to_string()
}

/// rmp #61: the determinism harness passes a closure that adds floats in
/// block order, and fails a closure whose addition order depends on
/// `concurrency`, naming the `concurrency` value and the row.
#[test]
fn determinism_harness_detects_order_dependence() {
    let xs: Vec<f64> = (0..1000).map(|i| 1.0 / f64::from(i + 1)).collect();
    let block_ordered = |c: usize| {
        let sched = Sched::new(xs.len(), c, true, None);
        let partial = sched.map(|_, r| xs[r].iter().sum::<f64>()).unwrap();
        vec![vec![Value::Float(partial.iter().sum())]]
    };
    assert!(determinism(block_ordered).is_ok());
    // One partial sum per worker: the order of additions depends on c.
    let per_worker = |c: usize| {
        let chunk = xs.len().div_ceil(c);
        let partial: Vec<f64> = xs.chunks(chunk).map(|p| p.iter().sum()).collect();
        vec![vec![int(0)], vec![Value::Float(partial.iter().sum())]]
    };
    let m = determinism(per_worker).unwrap_err();
    assert!(m.concurrency > 1 && m.row == 1, "{m}");
    let text = m.to_string();
    assert!(text.contains(&format!("concurrency {}", m.concurrency)) && text.contains("row 1"));
    assert_eq!(
        first_difference(&[vec![int(1)]], &[vec![int(1)], vec![int(2)]]).map(|d| d.0),
        Some(1)
    );
}

/// rmp #61, #241: the worker-count probe reports k for a call that starts
/// k worker tasks, for k = 1, 4 and 16; the tasks run on the pool's
/// threads, created once: a second call creates no thread.
#[test]
fn worker_count_probe_counts_threads() {
    let threads = || {
        std::fs::read_dir("/proc/self/task")
            .expect("procfs")
            .filter_map(Result::ok)
            .filter(|t| {
                std::fs::read_to_string(t.path().join("comm"))
                    .is_ok_and(|c| c.starts_with("lpg-worker-"))
            })
            .count()
    };
    sched::workers(1, None, |_| {}).unwrap();
    // The pool's threads name themselves after the pool is built: wait
    // until all of them are listed (rayon-core starts them
    // asynchronously).
    let size = crate::workers::pool()
        .expect("the pool")
        .current_num_threads();
    let start = std::time::Instant::now();
    while threads() < size && start.elapsed() < std::time::Duration::from_secs(5) {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let pool = threads();
    assert_eq!(pool, size, "the pool's threads");
    for k in [1, 4, 16] {
        let key = format!("probe-self-test-{k}");
        let ran = AtomicUsize::new(0);
        sched::workers(k, Some(&key), |_| {
            ran.fetch_add(1, Ordering::Relaxed);
        })
        .unwrap();
        assert_eq!(ran.into_inner(), k);
        assert_eq!(probe::take(&key), Some(k));
        assert_eq!(probe::take(&key), None);
    }
    assert_eq!(threads(), pool, "the pool's threads are reused");
}

/// The parameter record: the common keys (`readConcurrency` after
/// `concurrency`, FR-ALG-008), `randomSeed`, the entry's and
/// `writeProperty`, in that order; the seed key defaults to 0.
#[test]
fn parameter_record_of_an_entry() {
    let e = &pagerank::ENTRY;
    let keys = super::keys(e, AlgoMode::Write);
    let names: Vec<&str> = keys.iter().map(|k| k.name).collect();
    assert_eq!(
        &names[..5],
        [
            "nodeLabels",
            "relationshipTypes",
            "concurrency",
            "readConcurrency",
            "orientation"
        ]
    );
    assert_eq!(names.last(), Some(&"writeProperty"));
    assert!(!names.contains(&"randomSeed"));
    let c = Config::parse(&empty(), &[SEED]).unwrap();
    assert_eq!(c.seed(), 0);
    let c = Config::parse(&record(&[("randomSeed", int(-1))]), &[SEED]).unwrap();
    assert_eq!(c.seed(), u64::MAX);
    // Every entry is registered under its stream and write names; an
    // entry without a stream mode (ALG-149) has a write mode.
    let r = crate::proc::Registry::with_builtins();
    for e in ENTRIES {
        assert!(r.get(e.stream).is_some() || (e.stream.is_empty() && e.write.is_some()));
        assert_eq!(
            e.write.is_some_and(|w| r.get(w).is_some()),
            e.write.is_some()
        );
    }
}

/// A read-only procedure that builds a projection of the working graph in
/// the caller's transaction and hands it to the test.
struct Probe {
    spec: Spec,
    orientation: Orientation,
    out: Mutex<Option<DiskProjection<u32>>>,
    /// Disk projections written from the in-memory oracle's arrays: the
    /// `REVERSE` and `UNDIRECTED` views, then the graph without its
    /// self-loops.
    views: Mutex<Vec<DiskProjection<u32>>>,
    /// The arrays of the disk projection and of the in-memory oracle.
    arrays: Mutex<Option<(Arrays, Arrays)>>,
    /// The PageRank outputs on the `u32` and the `usize` projection.
    ranks: Mutex<Vec<super::Output>>,
    /// The heap peak of the build on the statement's thread
    /// (`allocation-counter`).
    heap: Mutex<u64>,
    /// The bytes the run reserved once the projection was built.
    reserved: Mutex<u64>,
    /// The bytes of the buffer-pool frames the build's page reads added
    /// (`Pool::grow`; the pool charges them to the accountant beyond its
    /// floor, which its fixed charge covers, never to the run).
    pool: Mutex<u64>,
    /// A second build in the same transaction, the pages now cached: its
    /// heap peak, reservation and the bytes of the frames it added.
    warm: Mutex<(u64, u64, u64)>,
    /// The arrays of a third build, on 16 workers.
    parallel: Mutex<Option<Arrays>>,
    /// Whether the first build took the label path (rmp #228).
    label_path: Mutex<Option<bool>>,
}

impl ReadProcedure for Probe {
    fn call(&self, cx: &mut ReadContext<'_>, _: &[Value]) -> Result<Rows, Error> {
        let g = cx.st.graph(cx.graph)?;
        let frames = |mem: &Mem<'_>| {
            mem.tx.engine().core().pool.buffer_frames() * crate::storage::page::PAGE_SIZE as u64
        };
        let mut mem = Mem::new(cx.tx, cx.st);
        let mut built = None;
        let before = frames(&mem);
        let info = allocation_counter::measure(|| {
            built = Some(projection::build(
                &mut mem,
                &g,
                &self.spec,
                self.orientation,
                1,
            ));
        });
        *self.label_path.lock().unwrap() = Some(projection::LABEL_PATH.with(std::cell::Cell::get));
        *self.heap.lock().unwrap() = info.bytes_max;
        *self.reserved.lock().unwrap() = mem.reserved();
        *self.pool.lock().unwrap() = frames(&mem) - before;
        let Any::Small(p) = built.expect("built")? else {
            panic!("a small projection");
        };
        // rmp #93: every disk array equals the array of the in-memory
        // builder of commit `57c9f23` on the same snapshot.
        let ram::Any::Small(r) = ram::build(&mut mem, &g, &self.spec, self.orientation)? else {
            panic!("a small oracle projection");
        };
        *self.arrays.lock().unwrap() = Some((Arrays::of(&p), Arrays::of_ram(&r)));
        let mut views = Vec::new();
        for o in [Orientation::Reverse, Orientation::Undirected] {
            let mut q = r.clone();
            q.orientation = o;
            views.push(projection::from_ram(&mut mem, &q)?);
        }
        views.push(projection::from_ram(&mut mem, &drop_self_loops(&r))?);
        *self.views.lock().unwrap() = views;
        // PageRank on the same projection with `usize` indexes.
        let wide = ram::Projection::<usize> {
            fwd: ram::Csr {
                row: r.fwd.row.clone(),
                col: r.fwd.col.iter().map(|x| *x as usize).collect(),
            },
            rev: ram::Csr {
                row: r.rev.row.clone(),
                col: r.rev.col.iter().map(|x| *x as usize).collect(),
            },
            ids: r.ids.clone(),
            edge_ids: r.edge_ids.clone(),
            rev_slot: r.rev_slot.clone(),
            edge_props: r.edge_props.clone(),
            node_props: r.node_props.clone(),
            edge_types: r.edge_types.clone(),
            labels: r.labels.clone(),
            orientation: r.orientation,
            vectors: r.vectors.clone(),
        };
        let n = p.node_count();
        let cfg = Config::parse(&empty(), &super::keys(&pagerank::ENTRY, AlgoMode::Stream))?;
        let mut outs = Vec::new();
        let small = Any::Small(p);
        let wide = Any::Large(projection::from_ram(&mut mem, &wide)?);
        for any in [&small, &wide] {
            let sched = Sched::new(n, 4, true, None);
            outs.push((pagerank::ENTRY.run)(&mut Run {
                mode: AlgoMode::Stream,
                graph: any,
                cfg: &cfg,
                sched: &sched,
                mem: &mut mem,
                args: &[],
                other: None,
            })?);
        }
        *self.ranks.lock().unwrap() = outs;
        let Any::Small(p) = small else { unreachable!() };
        *self.out.lock().unwrap() = Some(p);
        drop(mem);
        // The warm build: the same projection, its pages in the pool.
        let mut mem = Mem::new(cx.tx, cx.st);
        let before = frames(&mem);
        let mut again = None;
        let info = allocation_counter::measure(|| {
            again = Some(projection::build(
                &mut mem,
                &g,
                &self.spec,
                self.orientation,
                1,
            ));
        });
        again.expect("built")?;
        *self.warm.lock().unwrap() = (info.bytes_max, mem.reserved(), frames(&mem) - before);
        drop(mem);
        // rmp #219: the build on 16 workers writes the same arrays.
        let mut mem = Mem::new(cx.tx, cx.st);
        let Any::Small(q) = projection::build(&mut mem, &g, &self.spec, self.orientation, 16)?
        else {
            panic!("a small projection");
        };
        *self.parallel.lock().unwrap() = Some(Arrays::of(&q));
        Ok(Box::new(std::iter::empty()))
    }
}

/// Builds the projection of `spec` in `s`'s database through [`Probe`].
async fn project(db: &Database, s: &Session, spec: Spec, orientation: Orientation) -> Arc<Probe> {
    let p = Arc::new(Probe {
        spec,
        orientation,
        out: Mutex::new(None),
        views: Mutex::new(Vec::new()),
        arrays: Mutex::new(None),
        ranks: Mutex::new(Vec::new()),
        heap: Mutex::new(0),
        reserved: Mutex::new(0),
        pool: Mutex::new(0),
        warm: Mutex::new((0, 0, 0)),
        parallel: Mutex::new(None),
        label_path: Mutex::new(None),
    });
    let name = format!("algo_probe_{}", Arc::as_ptr(&p) as usize);
    db.register_procedure(Signature::new(&name, vec![], &[]), p.clone())
        .unwrap();
    exec(s, &format!("CALL {name}()")).await;
    let (disk, oracle) = p.arrays.lock().unwrap().take().expect("built");
    assert_eq!(
        disk, oracle,
        "rmp #93: a disk array differs from the oracle's"
    );
    assert_eq!(
        p.parallel
            .lock()
            .unwrap()
            .take()
            .expect("built on 16 workers"),
        disk,
        "rmp #219: the projection built on 16 workers differs"
    );
    p
}

/// The second column of `gql`, whose first is a `nodeId`, in its order.
async fn by_node(s: &Session, gql: &str) -> Vec<f64> {
    let mut rows = rows(s, gql, Parameters::new())
        .await
        .unwrap_or_else(|e| panic!("{gql}: {e}"));
    rows.sort_by_key(|r| match r[0] {
        Value::Int(id) => id,
        ref v => panic!("{gql}: {v:?} is no nodeId"),
    });
    rows.iter()
        .map(|r| match r[1] {
            Value::Int(i) => i as f64,
            Value::Float(x) => x,
            ref v => panic!("{gql}: {v:?} is no number"),
        })
        .collect()
}

/// rmp #580: the disk projection of a graph of directed and undirected edges,
/// self-loops and parallel edges among them, holds the arrays of the oracle in
/// each orientation, on 1 and 16 workers. An algorithm sees in an undirected
/// edge what it sees in two opposite directed edges in `NATURAL` and `REVERSE`,
/// and in one directed edge in `UNDIRECTED`.
#[test]
fn an_undirected_edge_projects_as_two_opposite_ones_or_as_one() {
    use rand::{RngExt, SeedableRng};
    current(async {
        for seed in 0..6u64 {
            let mut r = rand::rngs::ChaCha8Rng::seed_from_u64(seed);
            let n = r.random_range(2..14usize);
            // (a, b, type, directed), `cap` the position.
            let edges: Vec<(usize, usize, &str, bool)> = (0..r.random_range(1..40))
                .map(|_| {
                    let a = r.random_range(0..n);
                    let b = if r.random_bool(0.2) {
                        a
                    } else {
                        r.random_range(0..n)
                    };
                    (a, b, if r.random() { "R" } else { "T" }, r.random_bool(0.4))
                })
                .collect();
            let (_d, db, s) = new_db(CAP).await;
            // `twofold`: each undirected edge as two directed ones, a self-loop as
            // one; `single`: as one from its lower end.
            exec(&s, "CREATE GRAPH /public/twofold ANY").await;
            exec(&s, "CREATE GRAPH /public/single ANY").await;
            for graph in ["lpg", "twofold", "single"] {
                let nodes: Vec<String> = (0..n).map(|i| format!("(n{i}:A {{uid: {i}}})")).collect();
                let mut parts = nodes;
                for (i, &(a, b, t, directed)) in edges.iter().enumerate() {
                    let (low, high) = (a.min(b), a.max(b));
                    let arrow = |a: usize, b: usize| format!("(n{a})-[:{t} {{cap: {i}}}]->(n{b})");
                    match graph {
                        _ if directed => parts.push(arrow(a, b)),
                        "lpg" => parts.push(format!("(n{a})~[:{t} {{cap: {i}}}]~(n{b})")),
                        "twofold" if a != b => parts.extend([arrow(a, b), arrow(b, a)]),
                        _ => parts.push(arrow(low, high)),
                    }
                }
                exec(
                    &s,
                    &format!("USE /public/{graph} INSERT {}", parts.join(", ")),
                )
                .await;
            }
            for types in [None, Some(vec!["T".to_owned()])] {
                let spec = Spec {
                    types,
                    edge_props: vec!["cap".into()],
                    edge_types: true,
                    ..Spec::default()
                };
                for o in [
                    Orientation::Natural,
                    Orientation::Reverse,
                    Orientation::Undirected,
                ] {
                    project(&db, &s, spec.clone(), o).await;
                }
            }
            for (o, like) in [
                ("NATURAL", "twofold"),
                ("REVERSE", "twofold"),
                ("UNDIRECTED", "single"),
            ] {
                for (call, yields) in [
                    ("gds.pageRank.stream", "score"),
                    ("gds.degree.stream", "score"),
                    ("gds.triangleCount.stream", "triangleCount"),
                ] {
                    if call == "gds.triangleCount.stream" && o != "UNDIRECTED" {
                        continue;
                    }
                    let of = |graph: &str| {
                        format!(
                            "USE /public/{graph} CALL {call}({{orientation: '{o}'}}) \
                             YIELD nodeId, {yields} RETURN nodeId, {yields} AS v"
                        )
                    };
                    let (got, want) = (by_node(&s, &of("lpg")).await, by_node(&s, &of(like)).await);
                    assert_eq!((got.len(), want.len()), (n, n));
                    // PageRank adds the shares of a node's edges in the order
                    // of the adjacency, which the two graphs do not share, so
                    // the last bits of its sums can differ.
                    let near = |(a, b): (&f64, &f64)| (a - b).abs() <= 1e-12 * b.abs();
                    assert!(
                        got.iter().zip(&want).all(near),
                        "seed {seed}: {call} {o}: {got:?}, {want:?}: {edges:?}"
                    );
                }
            }
        }
    });
}

/// rmp #63: a multigraph projection keeps every parallel edge; its
/// forward and reverse rows equal the adjacency the graph's edges give;
/// orientation views; label, type and property arrays; petgraph's
/// `toposort`, `kosaraju_scc` and `dinics` run on it; PageRank gives the
/// same output on `u32` and `usize` indexes.
#[test]
fn projection_keeps_the_multigraph_and_runs_petgraph() {
    current(async {
        let (_d, db, s) = new_db(CAP).await;
        // On disk: the test counts the projection's block reads (rmp
        // #240 round 2: arrays that fit the cap stay in memory).
        db.engine_handle()
            .core()
            .free_off
            .store(true, std::sync::atomic::Ordering::Relaxed);
        // a→b twice (parallel), a→c, b→c, c→c (self-loop), d isolated;
        // an edge of type T and a node e without label A.
        rows(
            &s,
            "INSERT (a:A {name: 'a', k: 1, w: 'x'}), (b:A {name: 'b', k: $f}), (c:A {name: 'c'}), \
             (d:A {name: 'd'}), (e:B {name: 'e'}), \
             (a)-[:R {cap: 3}]->(b), (a)-[:R {cap: 4}]->(b), (a)-[:R {cap: 1}]->(c), \
             (b)-[:R {cap: 5}]->(c), (c)-[:R]->(c), (a)-[:T]->(c), (e)-[:R]->(a)",
            param("f", Value::Float(2.5)),
        )
        .await
        .unwrap();
        let ids: BTreeMap<String, u64> =
            rows(&s, "MATCH (n) RETURN n, n.name AS name", Parameters::new())
                .await
                .unwrap()
                .into_iter()
                .map(|r| match (&r[0], &r[1]) {
                    (Value::Node(id), Value::String(name)) => (name.to_string(), *id),
                    _ => panic!("{r:?}"),
                })
                .collect();
        let spec = Spec {
            labels: Some(vec!["A".into()]),
            types: Some(vec!["R".into()]),
            edge_props: vec!["cap".into()],
            node_props: vec!["k".into(), "w".into()],
            ..Spec::default()
        };
        let probe = project(&db, &s, spec.clone(), Orientation::Natural).await;
        let p = probe.out.lock().unwrap().take().unwrap();
        let ix = |n: &str| p.dense(ids[n]).unwrap();
        assert_eq!(p.node_count(), 4, "e has no label A");
        assert_eq!(p.dense(ids["e"]), None);
        // The edges a→b ×2, a→c, b→c, c→c of type R between A nodes.
        let mut fwd: Vec<(usize, usize, f64)> = (0..4)
            .flat_map(|v| p.out(v).map(move |(t, slot)| (v, t as usize, slot)))
            .map(|(v, t, slot)| (v, t, p.edge_prop(0, slot)))
            .collect();
        fwd.sort_by(|x, y| x.partial_cmp(y).unwrap());
        let (a, b, c) = (ix("a"), ix("b"), ix("c"));
        let mut want = vec![
            (a, b, 3.0),
            (a, b, 4.0),
            (a, c, 1.0),
            (b, c, 5.0),
            (c, c, f64::NAN),
        ];
        want.sort_by(|x, y| x.0.cmp(&y.0).then(x.1.cmp(&y.1)).then(x.2.total_cmp(&y.2)));
        assert_eq!(fwd.len(), want.len());
        for (g, w) in fwd.iter().zip(&want) {
            assert_eq!((g.0, g.1), (w.0, w.1));
            assert!(g.2 == w.2 || (g.2.is_nan() && w.2.is_nan()));
        }
        // Every read was a positioned block read, counted (design Q7).
        assert!(p.reads() > 0);
        // rmp #240: the weighted iterators give the entries of `out` and
        // `inc` with the bits of `edge_prop(0, slot)`, or 1.0 unweighted.
        for v in 0..4 {
            let plain: Vec<(u32, usize)> = p.out(v).collect();
            let weighted: Vec<(u32, usize, f64)> = p.out_w(v, true).collect();
            assert_eq!(plain.len(), weighted.len());
            for ((t, s), (tw, sw, w)) in plain.iter().zip(&weighted) {
                assert_eq!((t, s), (tw, sw));
                assert_eq!(w.to_bits(), p.edge_prop(0, *s).to_bits());
            }
            let plain: Vec<(u32, usize)> = p.inc(v).collect();
            let weighted: Vec<(u32, usize, f64)> = p.inc_w(v, true).collect();
            assert_eq!(plain.len(), weighted.len());
            for ((t, s), (tw, sw, w)) in plain.iter().zip(&weighted) {
                assert_eq!((t, s), (tw, sw));
                assert_eq!(w.to_bits(), p.edge_prop(0, *s).to_bits());
            }
            assert!(p.out_w(v, false).all(|(_, _, w)| w == 1.0));
        }
        // Reverse rows are the same edges seen from their targets.
        let mut rev: Vec<(usize, usize)> = (0..4)
            .flat_map(|v| p.inc(v).map(move |(u, _)| (u as usize, v)))
            .collect();
        rev.sort_unstable();
        let mut fwd_pairs: Vec<(usize, usize)> = fwd.iter().map(|e| (e.0, e.1)).collect();
        fwd_pairs.sort_unstable();
        assert_eq!(rev, fwd_pairs);
        // Every reverse entry points at the forward slot of the same edge.
        for v in 0..4 {
            for (u, slot) in p.inc(v) {
                assert!(p.out(u as usize).any(|(t, s)| t as usize == v && s == slot));
            }
        }
        // Node property arrays: numbers, else NaN.
        assert_eq!(p.node_prop(0, a), 1.0);
        assert_eq!(p.node_prop(0, b), 2.5);
        assert!(p.node_prop(0, c).is_nan() && p.node_prop(1, a).is_nan());
        // Orientation views: REVERSE swaps, UNDIRECTED sees both ends and
        // the self-loop twice.
        let views = std::mem::take(&mut *probe.views.lock().unwrap());
        let (r, u) = (&views[0], &views[1]);
        assert_eq!(r.out_degree(c), p.inc(c).count());
        assert_eq!(u.out_degree(c), 4, "a→c, b→c and c→c twice");
        assert_eq!(u.out_degree(a), 3);
        // petgraph functions compile and run on the projection; without
        // the self-loop the graph is acyclic.
        let dag = &views[2];
        let order = petgraph::algo::toposort(dag, None).unwrap();
        assert_eq!(order.len(), 4);
        assert!(
            petgraph::algo::toposort(&p, None).is_err(),
            "the self-loop is a cycle"
        );
        let scc = petgraph::algo::kosaraju_scc(&p);
        assert_eq!(scc.len(), 4);
        let (flow, _) = petgraph::algo::dinics(dag, a as u32, c as u32);
        assert_eq!(flow, 1.0 + 5.0, "a→c (1) and a→b→c (min(3 + 4, 5))");
        // Edge-type filter: with every type, the T edge joins.
        let all = project(
            &db,
            &s,
            Spec {
                types: None,
                ..spec
            },
            Orientation::Natural,
        )
        .await;
        assert_eq!(all.out.lock().unwrap().as_ref().unwrap().edge_count(), 6);
        // PageRank: the same output on u32 and usize indexes.
        let outs = std::mem::take(&mut *probe.ranks.lock().unwrap());
        assert_eq!(outs.len(), 2);
        assert_eq!(outs[0], outs[1]);
        db.close().await.unwrap();
    });
}

/// `p` without its self-loops, rebuilt from its forward rows.
fn drop_self_loops(p: &ram::Projection<u32>) -> ram::Projection<u32> {
    let n = p.ids.len();
    let mut fwd = ram::Csr {
        row: vec![0],
        col: Vec::new(),
    };
    let mut edges = Vec::new();
    let mut props = Vec::new();
    for v in 0..n {
        for slot in p.fwd.row[v]..p.fwd.row[v + 1] {
            let t = p.fwd.col[slot];
            if t as usize != v {
                fwd.col.push(t);
                edges.push((v, t as usize, fwd.col.len() - 1));
                if let Some(w) = p.edge_props.first() {
                    props.push(w[slot]);
                }
            }
        }
        fwd.row.push(fwd.col.len());
    }
    let mut rev = ram::Csr {
        row: vec![0],
        col: Vec::new(),
    };
    let mut rev_slot = Vec::new();
    for v in 0..n {
        for (u, _, slot) in edges.iter().filter(|e| e.1 == v) {
            rev.col.push(*u as u32);
            rev_slot.push(*slot);
        }
        rev.row.push(rev.col.len());
    }
    ram::Projection {
        ids: p.ids.clone(),
        fwd,
        rev,
        edge_ids: (0..edges.len() as u64).collect(),
        rev_slot,
        edge_props: if p.edge_props.is_empty() {
            Vec::new()
        } else {
            vec![props]
        },
        node_props: Vec::new(),
        edge_types: Vec::new(),
        labels: (Vec::new(), Vec::new()),
        orientation: Orientation::Natural,
        vectors: Vec::new(),
    }
}

/// The PageRank cases compared with GDS 2026.09.0 on the Zipf fixture
/// (`docs/evidence/lab-sprint-5/gds_oracle.sh`, rule F with the entry's
/// `tolerance`).
fn zipf_cases(f: &Fixture) -> Vec<Case> {
    let sources = Value::List(
        [0, 7, 42]
            .iter()
            .map(|u| Value::Node(f.ids[*u]))
            .collect::<Vec<_>>()
            .into(),
    );
    let case = |name, config, expected| Case {
        name,
        config,
        expected,
        columns: ("nodeId", "score"),
        rule: Rule::Float(1e-7),
    };
    vec![
        case("natural", empty(), "zipf300.gds.pagerank.natural.jsonl"),
        case(
            "converged",
            record(&[("maxIterations", int(100))]),
            "zipf300.gds.pagerank.converged.jsonl",
        ),
        case(
            "weighted",
            record(&[("relationshipWeightProperty", txt("weight"))]),
            "zipf300.gds.pagerank.weighted.jsonl",
        ),
        case(
            "personalised",
            record(&[("sourceNodes", sources)]),
            "zipf300.gds.pagerank.personalised.jsonl",
        ),
        case(
            "reverse",
            record(&[("orientation", txt("REVERSE"))]),
            "zipf300.gds.pagerank.reverse.jsonl",
        ),
        case(
            "undirected",
            record(&[("orientation", txt("undirected"))]),
            "zipf300.gds.pagerank.undirected.jsonl",
        ),
        Case {
            rule: Rule::Float(1e-4),
            ..case(
                "scaled",
                record(&[
                    ("scaler", txt("L2NORM")),
                    ("dampingFactor", Value::Float(0.5)),
                    ("tolerance", Value::Float(1e-4)),
                    ("maxIterations", int(7)),
                ]),
                "zipf300.gds.pagerank.scaled.jsonl",
            )
        },
    ]
}

/// rmp #63 (FR-ALG-002, FR-ALG-006, FR-ALG-007): on the seeded Zipf
/// fixture, every PageRank case is bit-equal at `concurrency` 1 to 16,
/// twice each, starts at most `concurrency` workers, and matches GDS under
/// rule F; `ranIterations` and `didConverge` equal GDS's; `CALL` and
/// `run_algorithm` give bit-equal rows on one snapshot.
#[test]
fn pagerank_is_deterministic_and_matches_gds() {
    current(async {
        let f = Fixture::load("zipf300", CAP).await;
        let worst = check_cases(&f, "gds.pageRank.stream", &zipf_cases(&f)).await;
        for (name, w) in &worst {
            eprintln!("PageRank {name}: largest relative difference to GDS {w:e}");
        }
        // ranIterations and didConverge against GDS's stats mode.
        for (config, file) in [
            (empty(), "zipf300.gds.pagerank.natural.stats.jsonl"),
            (
                record(&[("maxIterations", int(100))]),
                "zipf300.gds.pagerank.converged.stats.jsonl",
            ),
            (
                record(&[("relationshipWeightProperty", txt("weight"))]),
                "zipf300.gds.pagerank.weighted.stats.jsonl",
            ),
            (
                record(&[
                    ("scaler", txt("L2NORM")),
                    ("dampingFactor", Value::Float(0.5)),
                    ("tolerance", Value::Float(1e-4)),
                    ("maxIterations", int(7)),
                ]),
                "zipf300.gds.pagerank.scaled.stats.jsonl",
            ),
        ] {
            let tx = f.s.begin(TransactionOptions::default()).await.unwrap();
            let config = with(&config, "writeProperty", txt("pr"));
            let row = drain(
                tx.execute("CALL gds.pageRank.write($c)", param("c", config))
                    .await
                    .unwrap(),
            )
            .await
            .unwrap()
            .remove(0);
            tx.rollback().await.unwrap();
            let gds = &expected(file)[0];
            eprintln!(
                "PageRank {file}: lpg ranIterations {:?} didConverge {:?}; GDS {} {}",
                row[0], row[1], gds["ranIterations"], gds["didConverge"]
            );
            assert_eq!(
                row[0],
                int(gds["ranIterations"].as_i64().unwrap()),
                "{file}"
            );
            assert_eq!(
                row[1],
                Value::Bool(gds["didConverge"].as_bool().unwrap()),
                "{file}"
            );
        }
        // CALL and the Rust API on one snapshot (FR-ALG-002).
        let tx = f.s.begin(TransactionOptions::default()).await.unwrap();
        let config = record(&[("relationshipWeightProperty", txt("weight"))]);
        let by_call = drain(
            tx.execute("CALL gds.pageRank.stream($c)", param("c", config.clone()))
                .await
                .unwrap(),
        )
        .await
        .unwrap();
        let by_api = drain(
            tx.run_algorithm(
                "gds.pageRank.stream",
                param("configuration", config.clone()),
            )
            .await
            .unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(first_difference(&by_call, &by_api), None);
        assert_eq!(by_call.len(), 300);
        tx.commit().await.unwrap();
        let by_session = drain(
            f.s.run_algorithm("gds.pageRank.stream", param("configuration", config))
                .await
                .unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(first_difference(&by_call, &by_session), None);
        // The Rust API's errors: an unknown routine, a key that is no
        // parameter.
        let e =
            f.s.run_algorithm("gds.pageRank.stats", Parameters::new())
                .await
                .unwrap_err();
        assert_eq!(e.code(), "42N08");
        let e =
            f.s.run_algorithm("show_indexes", Parameters::new())
                .await
                .unwrap_err();
        assert_eq!(e.code(), "42N08");
        let e =
            f.s.run_algorithm("gds.pageRank.stream", param("graphName", txt("g")))
                .await
                .unwrap_err();
        assert_eq!(e.code(), "22N11");
        f.db.close().await.unwrap();
    });
}

/// rmp #61 and #63 on the karate club: NetworkX's PageRank values sum to
/// 1 within 1e-12; lpg's `UNDIRECTED` PageRank matches GDS's 34 rows.
#[test]
fn karate_pagerank_matches_the_oracles() {
    let nx = expected("karate.nx.pagerank.jsonl");
    assert_eq!(nx.len(), 34);
    let sum: f64 = nx.iter().map(|m| m["value"].as_f64().unwrap()).sum();
    assert!((sum - 1.0).abs() <= 1e-12, "{sum}");
    current(async {
        let f = Fixture::load("karate", CAP).await;
        let rows = f
            .call(
                "gds.pageRank.stream",
                record(&[("orientation", txt("UNDIRECTED"))]),
            )
            .await
            .unwrap();
        let want = expected_by_key("karate.gds.pagerank.undirected.jsonl", "nodeId", "score");
        assert_eq!(want.len(), 34);
        let worst = compare(Rule::Float(1e-7), &f.by_uid(&rows), &want).unwrap();
        eprintln!("PageRank karate: largest relative difference to GDS {worst:e}");
        f.db.close().await.unwrap();
    });
}

/// rmp #63 (FR-ALG-006): without `concurrency`, a 2-block projection runs
/// on 2 workers (more than one, at most 4); with 1, one; a 1-node
/// projection, one; for k in 1 to 16, at most k (here min(k, blocks)).
#[test]
fn worker_counts_follow_concurrency() {
    current(async {
        let (_d, db, s) = new_db(CAP).await;
        let key = probe_key(&db);
        exec(&s, "INSERT (a:A)-[:R]->(b:A)").await;
        let workers = |config: Value| {
            let (s, key) = (&s, &key);
            async move {
                probe::take(key);
                rows(s, "CALL gds.pageRank.stream($c)", param("c", config))
                    .await
                    .unwrap();
                probe::take(key).unwrap()
            }
        };
        let two = workers(empty()).await;
        assert!(two > 1 && two <= 4, "{two} workers on 2 blocks");
        assert_eq!(workers(record(&[("concurrency", int(1))])).await, 1);
        let lone = record(&[("nodeLabels", txt("Lone"))]);
        exec(&s, "INSERT (:Lone)").await;
        exec(&s, "MATCH (n:Lone) DELETE n").await;
        assert_eq!(workers(lone.clone()).await, 1, "no node: one worker");
        exec(&s, "INSERT (:Lone)").await;
        assert_eq!(workers(lone).await, 1, "a 1-node projection: one worker");
        db.close().await.unwrap();
        let f = Fixture::load("zipf300", CAP).await;
        let key = probe_key(&f.db);
        let blocks = Sched::new(300, 1, true, None).blocks();
        for k in 1..=16 {
            probe::take(&key);
            f.call("gds.pageRank.stream", record(&[("concurrency", int(k))]))
                .await
                .unwrap();
            let w = probe::take(&key).unwrap();
            // At most the pool's threads (rmp #241 round 2, A2).
            let want = crate::workers::cap(k as usize).min(blocks);
            assert_eq!(w, want, "concurrency {k}");
        }
        let e = f
            .call("gds.pageRank.stream", record(&[("concurrency", int(0))]))
            .await
            .unwrap_err();
        assert_eq!(e.code(), "22N11");
        f.db.close().await.unwrap();
    });
}

/// rmp #63 (FR-ALG-004): a label filter returns only nodes of the label; a
/// node another transaction commits after the snapshot is absent; a
/// projection the memory refuses fails the statement with a GQLSTATUS
/// error and aborts the transaction; the accountant never exceeds the
/// cap.
#[test]
fn filters_snapshot_and_memory_cap() {
    current(async {
        let (_d, db, s) = new_db(CAP).await;
        exec(
            &s,
            "INSERT (a:A)-[:R]->(b:B), (b)-[:R]->(c:A&B), (c)-[:R]->(a), (d:B)-[:R]->(a)",
        )
        .await;
        let ids = |rows: &[Vec<Value>]| -> BTreeSet<u64> {
            rows.iter()
                .map(|r| match r[0] {
                    Value::Int(i) => i.cast_unsigned(),
                    _ => panic!(),
                })
                .collect()
        };
        let only_a = rows(
            &s,
            "CALL gds.pageRank.stream($c)",
            param("c", record(&[("nodeLabels", txt("A"))])),
        )
        .await
        .unwrap();
        let a_nodes: BTreeSet<u64> = rows(&s, "MATCH (n:A) RETURN n", Parameters::new())
            .await
            .unwrap()
            .into_iter()
            .map(|r| match r[0] {
                Value::Node(id) => id,
                _ => panic!(),
            })
            .collect();
        assert_eq!(ids(&only_a), a_nodes);
        assert_eq!(a_nodes.len(), 2);
        // Snapshot: a node committed by another session after T's snapshot.
        let t = s.begin(TransactionOptions::default()).await.unwrap();
        let before = drain(
            t.execute("CALL gds.pageRank.stream()", Parameters::new())
                .await
                .unwrap(),
        )
        .await
        .unwrap();
        let other = db.session(OWNER, None, None).await.unwrap();
        exec(&other, "INSERT (:A)-[:R]->(:A)").await;
        let after = drain(
            t.execute("CALL gds.pageRank.stream()", Parameters::new())
                .await
                .unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(ids(&before), ids(&after));
        assert_eq!(after.len(), 4);
        t.commit().await.unwrap();
        assert_eq!(
            rows(&s, "CALL gds.pageRank.stream()", Parameters::new())
                .await
                .unwrap()
                .len(),
            6
        );
        // The transaction's memory limit below the projection: 51N73.
        let mut limits = s.limits();
        limits.memory = Some(1024);
        s.set_limits(limits);
        let t = s.begin(TransactionOptions::default()).await.unwrap();
        let e = fails(&t, "CALL gds.pageRank.stream()", Parameters::new()).await;
        assert_eq!(e.code(), "51N73", "{e}");
        let e2 = t
            .execute("MATCH (n) RETURN n", Parameters::new())
            .await
            .unwrap_err();
        assert_eq!(e2.code(), "25N05", "the transaction is aborted: {e2}");
        let _ = t.rollback().await;
        limits.memory = None;
        s.set_limits(limits);
        // The memory cap: every byte the pool can give is taken, so the
        // projection's first chunk is refused: 51N72.
        let engine = db.engine_handle();
        let mut taken = Vec::new();
        while let Ok(r) = engine.core().pool.reserve(64 << 10) {
            taken.push(r);
        }
        let t = s.begin(TransactionOptions::default()).await.unwrap();
        let e = fails(&t, "CALL gds.pageRank.stream()", Parameters::new()).await;
        assert_eq!(e.code(), "51N72", "{e}");
        let e2 = t
            .execute("MATCH (n) RETURN n", Parameters::new())
            .await
            .unwrap_err();
        assert_eq!(e2.code(), "25N05", "the transaction is aborted: {e2}");
        let _ = t.rollback().await;
        drop(taken);
        let acc = engine.accountant();
        assert!(
            acc.peak() <= acc.cap(),
            "peak {} over cap {}",
            acc.peak(),
            acc.cap()
        );
        db.close().await.unwrap();
    });
}

/// rmp #63 (FR-ALG-003, FR-ALG-007, FR-LIM-007): `.write` in a transaction
/// that rolls back leaves no score property, and committed writes the
/// stream's values; `.stream` changes no property; a write-back the cap
/// refuses fails with 51N72; `.stats` is no routine (42N08); a graph-name
/// argument is refused; the modes have GDS's columns.
#[test]
fn write_mode_and_signatures() {
    current(async {
        let (_d, db, s) = new_db(CAP).await;
        exec(
            &s,
            "INSERT (a:A)-[:R]->(b:A), (b)-[:R]->(c:A), (c)-[:R]->(a), (c)-[:R]->(b)",
        )
        .await;
        let count = |s: &Session| {
            let s = s.clone();
            async move {
                rows(
                    &s,
                    "MATCH (n) WHERE n.pr IS NOT NULL RETURN count(*) AS c",
                    Parameters::new(),
                )
                .await
                .unwrap()[0][0]
                    .clone()
            }
        };
        let w = record(&[("writeProperty", txt("pr"))]);
        let t = s.begin(TransactionOptions::default()).await.unwrap();
        let row = drain(
            t.execute("CALL gds.pageRank.write($c)", param("c", w.clone()))
                .await
                .unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(row.len(), 1);
        assert_eq!(row[0][7], int(3), "nodePropertiesWritten");
        t.rollback().await.unwrap();
        assert_eq!(count(&s).await, int(0));
        let stream = rows(&s, "CALL gds.pageRank.stream()", Parameters::new())
            .await
            .unwrap();
        assert_eq!(stream.len(), 3);
        assert_eq!(count(&s).await, int(0), "stream writes nothing");
        let row = rows(&s, "CALL gds.pageRank.write($c)", param("c", w.clone()))
            .await
            .unwrap();
        let Value::Record(conf) = &row[0][8] else {
            panic!()
        };
        assert!(
            conf.iter()
                .any(|(k, v)| &**k == "writeProperty" && *v == txt("pr"))
        );
        assert!(
            conf.iter()
                .any(|(k, v)| &**k == "dampingFactor" && *v == Value::Float(0.85))
        );
        let Value::Record(dist) = &row[0][2] else {
            panic!()
        };
        assert_eq!(dist.len(), 9);
        let written: BTreeMap<i64, Value> =
            rows(&s, "MATCH (n) RETURN n, n.pr AS pr", Parameters::new())
                .await
                .unwrap()
                .into_iter()
                .map(|r| match r[0] {
                    Value::Node(id) => (id.cast_signed(), r[1].clone()),
                    _ => panic!(),
                })
                .collect();
        let streamed: BTreeMap<i64, Value> = stream
            .into_iter()
            .map(|r| match r[0] {
                Value::Int(id) => (id, r[1].clone()),
                _ => panic!(),
            })
            .collect();
        assert_eq!(written, streamed);
        // Errors of the mode and the arguments.
        for (gql, code) in [
            ("CALL gds.pageRank.stats($c)", "42N08"),
            ("CALL gds.pageRank.mutate($c)", "42N08"),
            ("CALL gds.pageRank.stream('g', $c)", "22N11"),
            ("CALL gds.pageRank.write()", "22N11"),
        ] {
            let e = rows(&s, gql, param("c", empty())).await.unwrap_err();
            assert_eq!(e.code(), code, "{gql}: {e}");
        }
        let e = rows(
            &s,
            "MATCH (n) CALL gds.pageRank.write($c) YIELD nodePropertiesWritten RETURN 1",
            param("c", w.clone()),
        )
        .await
        .unwrap_err();
        assert_eq!(e.code(), "42N02", "a write mode in a query: {e}");
        let r = crate::proc::Registry::with_builtins();
        let cols = |name: &str| r.get(name).unwrap().get().sig.columns.clone();
        assert_eq!(cols("gds.pageRank.stream"), ["nodeId", "score"]);
        assert_eq!(cols("gds.pageRank.write"), super::RANK_WRITE);
        assert_eq!(
            r.get("gds.pageRank.write").unwrap().get().mode(),
            crate::proc::Mode::ReadWrite
        );
        db.close().await.unwrap();

        // A write-back with big node records and only a little more than the
        // projection's first chunk left: its writes spill (FR-ALG-003,
        // FR-LIM-007, rmp #87), so the statement succeeds; its large commit's
        // minimum workspace (a cursor per spilled run) does not fit, so the
        // commit fails with 51N72 and writes nothing (FR-LIM-008). With the
        // memory free again, the same write-back commits. Until rmp #87 the
        // statement itself failed with 51N72.
        let (_d, db, s) = new_db(CAP).await;
        let big = Value::string(&"x".repeat(20_000));
        let text = format!("INSERT {}", vec!["(:Heavy {s: $s})"; 20].join(", "));
        rows(&s, &text, param("s", big)).await.unwrap();
        let engine = db.engine_handle();
        let acc = engine.accountant();
        let scored = |s: &Session| {
            let s = s.clone();
            async move {
                rows(
                    &s,
                    "MATCH (n:Heavy) WHERE n.pr IS NOT NULL RETURN count(*) AS c",
                    Parameters::new(),
                )
                .await
                .unwrap()[0][0]
                    .clone()
            }
        };
        let mut taken = Vec::new();
        while let Ok(r) = engine.core().pool.reserve(64 << 10) {
            taken.push(r);
        }
        // What is left below 64 KiB too, so that the free memory below
        // does not depend on the pool's fixed charge modulo 64 KiB (rmp #197:
        // an 8-byte larger frame moved it by 32 KiB and the statement no
        // longer fitted).
        let mut rest = Vec::new();
        while let Ok(r) = engine.core().pool.reserve(1 << 10) {
            rest.push(r);
        }
        // 312 KiB free: the run's 128 KiB chunk fits, 20 × 20 KB of new
        // records do not, so the write set spills. Measured 2026-12-14: the
        // statement needs more than 296 KiB (fails at 256 + 40 KiB) and the
        // commit still fails at 256 + 64 KiB; 312 KiB is inside that window.
        taken.truncate(taken.len() - 5);
        for _ in 0..8 {
            rest.push(engine.core().pool.reserve(1 << 10).unwrap());
        }
        let t = s.begin(TransactionOptions::default()).await.unwrap();
        let row = drain(
            t.execute("CALL gds.pageRank.write($c)", param("c", w.clone()))
                .await
                .unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(row[0][7], int(20), "nodePropertiesWritten");
        let e = t.commit().await.unwrap_err();
        assert_eq!(e.code(), "51N72", "{e}");
        assert_eq!(scored(&s).await, int(0), "the failed commit wrote nothing");
        assert!(acc.peak() <= acc.cap());
        drop(taken);
        drop(rest);
        let t = s.begin(TransactionOptions::default()).await.unwrap();
        let row = drain(
            t.execute("CALL gds.pageRank.write($c)", param("c", w))
                .await
                .unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(row[0][7], int(20), "nodePropertiesWritten");
        t.commit().await.unwrap();
        assert_eq!(scored(&s).await, int(20), "every :Heavy node has its score");
        assert!(acc.peak() <= acc.cap());
        db.close().await.unwrap();
    });
}

/// Laboratory record (rmp #63): the accountant's peak against the cap and
/// the projection's bytes on a seeded Zipf graph of 20 000 nodes and
/// 200 000 edges; run under `docs/evidence/lab-sprint-5/heaptrack.sh` for
/// the heap peak of the projection.
#[test]
#[ignore = "laboratory measurement"]
fn lab_zipf_projection_memory() {
    current(async {
        let files = tempfile::tempdir().unwrap();
        let g = crate::test_support::generator::power_law(11, 20_000, 200_000, true, true);
        crate::test_support::generator::write_oracle(files.path(), &g);
        let cap: u64 = 64 << 20;
        let (_d, db, s) = new_db(cap).await;
        crate::test_support::generator::load_oracle(&s, files.path()).await;
        let engine = db.engine_handle();
        let before = engine.accountant().peak();
        let probe = project(&db, &s, Spec::default(), Orientation::Natural).await;
        let bytes = probe.out.lock().unwrap().as_ref().unwrap().disk_bytes();
        let heap = *probe.heap.lock().unwrap();
        let reserved = *probe.reserved.lock().unwrap();
        let pool = *probe.pool.lock().unwrap();
        let (warm_heap, warm_reserved, warm_pool) = *probe.warm.lock().unwrap();
        let pr = rows(
            &s,
            "CALL gds.pageRank.write($c)",
            param("c", record(&[("writeProperty", txt("pr"))])),
        )
        .await
        .unwrap();
        let acc = engine.accountant();
        eprintln!(
            "LAB zipf 20000/200000: projection arrays {bytes} B; heap peak of the build {heap} B, reserved by the run {reserved} B, pool frames charged during the build {pool} B; warm build: heap peak {warm_heap} B, reserved {warm_reserved} B, pool frames {warm_pool} B; accountant peak before {before} B, after {} B, cap {} B; ranIterations {:?}",
            acc.peak(),
            acc.cap(),
            pr[0][0]
        );
        assert!(acc.peak() <= acc.cap());
        // rmp #70: the build's heap beyond the run's reservation is the
        // pool's frames, which the pool charges to the accountant itself;
        // with the pages cached, the build allocates no frame and its heap
        // peak stays within its reservation.
        assert!(heap <= reserved + pool, "uncharged heap in the cold build");
        assert_eq!(warm_pool, 0, "the warm build adds no pool frame");
        assert!(
            warm_heap <= warm_reserved,
            "uncharged heap in the warm build"
        );
        db.close().await.unwrap();
    });
}

/// Every entry declares its procedures and columns; a write mode reports
/// what it wrote.
#[test]
fn every_entry_has_its_columns() {
    for e in ENTRIES {
        assert!(
            !e.algs.is_empty() && (!e.stream_columns.is_empty() || e.stream.is_empty()),
            "{e:?}"
        );
        // GDS's modularity optimisation reports `nodes`, not
        // `nodePropertiesWritten` (`algorithm-entries.md`, ALG-065); its
        // k-spanning tree and K-1 colouring report no written count
        // (ALG-149, ALG-176).
        assert!(
            e.write.is_none()
                || e.write_columns.iter().any(|c| c.ends_with("Written"))
                || matches!(e.algs, [65] | [149] | [176]),
            "{e:?}"
        );
        assert!(format!("{e:?}").starts_with(e.stream));
    }
}

/// The error of `gql` in `t`, whether the statement fails when it starts
/// or while its rows are pulled.
async fn fails(t: &crate::Transaction, gql: &str, params: Parameters) -> Error {
    match t.execute(gql, params).await {
        Err(e) => e,
        Ok(st) => drain(st).await.expect_err("the statement fails"),
    }
}

/// Loads a seeded graph of the laboratory generator (`n` nodes, `m`
/// edges with `weight`, uniform ends, self-loops and parallel edges) into
/// `s`'s database by the fast load.
async fn load_lab(s: &Session, seed: u64, n: usize, m: usize) {
    let files = tempfile::tempdir().expect("a directory for the CSV files");
    let g = crate::test_support::generator::power_law(seed, n, m, false, true);
    crate::test_support::generator::write_oracle(files.path(), &g);
    crate::test_support::generator::load_oracle(s, files.path()).await;
}

/// A seeded random multigraph in `s` (rmp #93 acceptance): `n` nodes with
/// labels `A`, `B`, both or none, a numeric, non-numeric or missing `k`,
/// a vector `v` (a list of floats, a number or missing); `m` edges of types `R` and
/// `T` between random ends, with parallel edges and self-loops, and
/// properties `w` (numeric or missing) and `x` (numeric or a string).
async fn random_multigraph(s: &Session, seed: u64, n: usize, m: usize) {
    use rand::{Rng, SeedableRng};
    let mut r = rand::rngs::ChaCha8Rng::seed_from_u64(seed);
    let mut parts = Vec::new();
    let mut ps = Parameters::new();
    for i in 0..n {
        let label = ["", ":A", ":B", ":A&B"][(r.next_u64() % 4) as usize];
        let k = match r.next_u64() % 4 {
            0 => String::new(),
            1 => ", k: 'text'".to_string(),
            2 => format!(", k: {}", r.next_u64() % 100),
            _ => format!(", k: {:e}", (r.next_u64() % 1000) as f64 / 8.0),
        };
        let v = match r.next_u64() % 3 {
            0 => String::new(),
            1 => format!(", v: {:e}", (r.next_u64() % 50) as f64 / 4.0),
            _ => {
                ps.insert(
                    format!("v{i}"),
                    Value::List(
                        vec![
                            Value::Float((r.next_u64() % 50) as f64 / 4.0),
                            Value::Float((r.next_u64() % 9) as f64),
                        ]
                        .into(),
                    ),
                );
                format!(", v: $v{i}")
            }
        };
        parts.push(format!("(n{i}{label} {{uid: {i}{k}{v}}})"));
    }
    let mut made = 0;
    while made < m {
        let a = (r.next_u64() % n as u64) as usize;
        let b = if r.next_u64() % 10 == 0 {
            a
        } else {
            (r.next_u64() % n as u64) as usize
        };
        let t = if r.next_u64() % 3 == 0 { "T" } else { "R" };
        let w = if r.next_u64() % 5 == 0 {
            String::new()
        } else {
            format!("w: {:e}, ", (r.next_u64() % 16) as f64 / 4.0)
        };
        let x = if r.next_u64() % 4 == 0 {
            "'s'".to_string()
        } else {
            format!("{}", r.next_u64() % 7)
        };
        // One edge in six gets a parallel twin.
        let copies = if r.next_u64() % 6 == 0 { 2 } else { 1 };
        for _ in 0..copies {
            parts.push(format!("(n{a})-[:{t} {{{w}x: {x}}}]->(n{b})"));
            made += 1;
        }
    }
    let gql = format!("INSERT {}", parts.join(", "));
    rows(s, &gql, ps)
        .await
        .unwrap_or_else(|e| panic!("{gql}: {e}"));
}

/// rmp #93: on seeded random multigraphs (labels, types, parallel edges,
/// self-loops, edge and node properties, vectors), every array of the
/// disk projection equals the array of the in-memory builder of commit
/// `57c9f23`, under every orientation and label, type and property
/// selection ([`project`] compares them).
#[test]
fn disk_arrays_equal_the_in_memory_builder_on_random_graphs() {
    current(async {
        for seed in [5u64, 6, 7] {
            let (_d, db, s) = new_db(CAP).await;
            random_multigraph(&s, seed, 40, 120).await;
            let specs = [
                Spec {
                    edge_props: vec!["w".into(), "x".into()],
                    node_props: vec!["k".into()],
                    vector_props: vec!["v".into()],
                    edge_types: true,
                    node_labels: true,
                    ..Spec::default()
                },
                Spec {
                    labels: Some(vec!["A".into()]),
                    types: Some(vec!["R".into()]),
                    edge_props: vec!["w".into()],
                    node_props: vec!["k".into(), "v".into()],
                    ..Spec::default()
                },
                Spec {
                    labels: Some(vec!["B".into(), "Z".into()]),
                    types: Some(vec!["T".into(), "Z".into()]),
                    ..Spec::default()
                },
                Spec {
                    labels: Some(vec!["Z".into()]),
                    ..Spec::default()
                },
            ];
            for spec in specs {
                for o in [
                    Orientation::Natural,
                    Orientation::Reverse,
                    Orientation::Undirected,
                ] {
                    project(&db, &s, spec.clone(), o).await;
                }
            }
            db.close().await.unwrap();
        }
    });
}

/// rmp #93: the projection build's heap does not grow with the edges: at
/// a fixed node count, `m` and `4m` edges give the same heap peak within
/// one block (allocation counter, on the warm build, whose pages are
/// cached, so that the pool's own growth is left out), every sort
/// spilling past an operator quota of 64 KiB.
#[test]
fn projection_heap_does_not_grow_with_the_edges() {
    current(async {
        let mut peaks = Vec::new();
        for m in [24_000usize, 96_000] {
            let (_d, db, s) = new_db(CAP).await;
            *db.engine_handle()
                .core()
                .spill_quota_override
                .lock()
                .unwrap() = Some(64 << 10);
            load_lab(&s, 3, 300, m).await;
            let spec = Spec {
                edge_props: vec!["weight".into()],
                ..Spec::default()
            };
            let p = project(&db, &s, spec, Orientation::Natural).await;
            assert_eq!(
                p.out.lock().unwrap().as_ref().unwrap().edge_count(),
                m,
                "every edge projected"
            );
            // The pool's frames for the pages the scans read are charged by
            // the pool itself and grow with the data, not with the build.
            peaks.push(
                p.heap
                    .lock()
                    .unwrap()
                    .saturating_sub(*p.pool.lock().unwrap()),
            );
            db.close().await.unwrap();
        }
        eprintln!(
            "rmp #93: build heap peak {} B at m, {} B at 4m",
            peaks[0], peaks[1]
        );
        assert!(
            peaks[1] <= peaks[0] + crate::storage::spill::BLOCK as u64,
            "the build's heap grew with the edges: {peaks:?}"
        );
    });
}

/// rmp #93: a read failure of the projection in the middle of a run (the
/// fault storage fails one positioned read) fails the statement: the
/// stream returns no row, the write mode writes nothing, and `tmp/` is
/// empty afterwards.
#[test]
fn a_read_failure_mid_run_fails_the_statement() {
    use crate::storage::Storage;
    use crate::storage::fault::{Fault, FaultStorage, Kind};
    current(async {
        let dir = graph_dir();
        let fault = Arc::new(FaultStorage::new(Box::new(crate::storage::FsStorage)));
        fault.skip_device_sync();
        let db = Database::create(
            dir.path(),
            fault.clone(),
            CAP,
            OWNER,
            Options::new(Arc::new(AllowAll)),
        )
        .await
        .expect("create");
        let s = db.session(OWNER, None, None).await.expect("session");
        // On disk: the test fails a read of the projection's files (rmp
        // #240 round 2: arrays that fit the cap stay in memory).
        db.engine_handle()
            .core()
            .free_off
            .store(true, std::sync::atomic::Ordering::Relaxed);
        load_lab(&s, 4, 500, 1500).await;
        let iterations = || record(&[("maxIterations", int(20)), ("tolerance", Value::Float(0.0))]);
        let stream = || ("CALL gds.pageRank.stream($c)", param("c", iterations()));
        let write = |property| {
            (
                "CALL gds.pageRank.write($c)",
                param("c", with(&iterations(), "writeProperty", txt(property))),
            )
        };
        // Each statement's own successful run, its reads counted; the next
        // run of the same statement fails at the read a quarter of the way
        // through. The count of one statement says nothing about another's,
        // and it varies with the workers' schedule, so the fault is armed
        // early and its firing is asserted (rmp #424). The projection keeps
        // the blocks it verified (rmp #218), so a run of this small graph
        // reads each block about once.
        crate::tx::tests::pause_gc(&db.engine_handle());
        let (gql, ps) = stream();
        rows(&s, gql, ps).await.unwrap();
        for (calibration, (gql, ps)) in [(stream(), stream()), (write("calibration"), write("pr"))]
        {
            let before = fault.count(Kind::ReadAt);
            rows(&s, calibration.0, calibration.1).await.unwrap();
            let per_run = fault.count(Kind::ReadAt) - before;
            assert!(per_run > 4, "{gql}: {per_run} reads per run");
            let armed = fault.count(Kind::ReadAt) + per_run / 4;
            fault.fail_nth(Kind::ReadAt, armed, Fault::Eio);
            let got = rows(&s, gql, ps).await;
            let read = fault.count(Kind::ReadAt);
            assert!(
                read >= armed,
                "{gql}: the fault never fired: {read} of {armed} reads"
            );
            assert!(got.is_err(), "{gql}: {} rows", got.map_or(0, |r| r.len()));
            assert!(
                fault
                    .list(&dir.path().join(crate::storage::spill::TMP))
                    .unwrap()
                    .is_empty(),
                "{gql}: tmp/ is empty"
            );
        }
        let written = rows(
            &s,
            "MATCH (n) WHERE n.pr IS NOT NULL RETURN count(*)",
            Parameters::new(),
        )
        .await
        .unwrap();
        assert_eq!(written[0][0], int(0), "no write-back");
        db.close().await.unwrap();
    });
}

/// rmp #95: when the memory refuses per-worker state for `concurrency`
/// workers, the run goes on with fewer (down to one) and returns the rows
/// of an unrestricted run at `concurrency` 4. Betweenness keeps
/// `49 n` bytes per worker; the transaction limit is lowered step by step
/// until a run succeeds with fewer than four workers.
#[test]
fn worker_reduction_keeps_the_results() {
    current(async {
        let (_d, db, s) = new_db(CAP).await;
        load_lab(&s, 5, 6000, 6000).await;
        let gql = "CALL gds.betweenness.stream($c)";
        let ps = |c: i64| {
            param(
                "c",
                record(&[
                    ("concurrency", int(c)),
                    ("samplingSize", int(8)),
                    ("samplingSeed", int(3)),
                ]),
            )
        };
        let key = probe_key(&db);
        probe::take(&key);
        // The unrestricted rows at `concurrency` 4 (the acceptance's
        // reference); the restricted runs ask for 8 workers, so that one
        // worker fewer frees more than the CALL operator's own charge for
        // the 6 000 rows (TS-20).
        let free = rows(&s, gql, ps(4)).await.unwrap();
        assert_eq!(probe::take(&key), Some(crate::workers::cap(4)));
        let mut reduced = None;
        let mut limit: u64 = 6 << 20;
        while limit > 64 << 10 {
            let mut limits = s.limits();
            limits.memory = Some(limit);
            s.set_limits(limits);
            let got = rows(&s, gql, ps(8)).await;
            let workers = probe::take(&key);
            eprintln!(
                "limit {limit} B: {:?}, {workers:?} worker(s)",
                got.as_ref().map(Vec::len).map_err(crate::Error::code)
            );
            if let Ok(got) = got
                && workers.is_some_and(|w| w < crate::workers::cap(8))
            {
                assert_eq!(first_difference(&free, &got), None, "limit {limit} B");
                reduced = Some((limit, workers));
            }
            limit = limit * 15 / 16;
        }
        let mut limits = s.limits();
        limits.memory = None;
        s.set_limits(limits);
        let (limit, workers) = reduced.expect("a limit at which fewer workers ran");
        eprintln!("rmp #95: {workers:?} worker(s) under a {limit} B limit, rows unchanged");
        db.close().await.unwrap();
    });
}

/// rmp #94: a sample of entries of each class runs under a transaction
/// memory limit smaller than the projection's arrays on disk and returns
/// the rows of the unrestricted run; a class-C entry whose bound exceeds
/// the limit fails with the memory error before computing (rmp #95).
#[test]
fn a_sample_of_each_class_runs_under_a_limit_below_the_projection() {
    current(async {
        let (_d, db, s) = new_db(CAP).await;
        let (n, m) = (4000u64, 80_000u64);
        load_lab(&s, 9, n as usize, m as usize).await;
        // The weighted projection's arrays: ids and two row arrays (8 B),
        // forward and reverse targets (4 B), edge ids and `rev_slot` (8 B),
        // the weight in both orders (8 B).
        let disk = 8 * n + 2 * 8 * (n + 1) + 2 * 4 * m + 2 * 8 * m + 2 * 8 * m;
        // The limit holds the fixed reservations of a run (the build's two
        // sort workspaces, the output spool and the run's own chunk, 128
        // KiB each, TS-20 Memory), one worker's state, and the CALL
        // operator's charge for the rows it passes on (TS-20).
        let limit: u64 = 2 << 20;
        assert!(disk > limit, "{disk} B on disk, limit {limit} B");
        let node = |uid: i64| {
            let s = &s;
            async move {
                rows(
                    s,
                    "MATCH (n) WHERE n.uid = $u RETURN n",
                    param("u", int(uid)),
                )
                .await
                .unwrap()[0][0]
                    .clone()
            }
        };
        let (a, b) = (node(1).await, node(2).await);
        let pair = |f: &str| {
            let mut ps = Parameters::new();
            ps.insert("a".into(), a.clone());
            ps.insert("b".into(), b.clone());
            ps.insert("c".into(), empty());
            (format!("CALL {f}($a, $b, $c)"), ps)
        };
        let call = |f: &str, c: Value| (format!("CALL {f}($c)"), param("c", c));
        let calls = [
            ("A* 112", pair("gds.linkprediction.adamicAdar")),
            ("A* 114", pair("gds.linkprediction.preferentialAttachment")),
            (
                "B 042",
                call(
                    "gds.pageRank.stream",
                    record(&[("relationshipWeightProperty", txt("weight"))]),
                ),
            ),
            ("B 083", call("gds.wcc.stream", empty())),
            (
                "B* 035",
                call(
                    "gds.betweenness.stream",
                    record(&[("samplingSize", int(10)), ("samplingSeed", int(1))]),
                ),
            ),
            ("B* 061", call("gds.louvain.stream", empty())),
            ("B* 120", call("gds.triangleCount.stream", empty())),
            ("B* 090", call("gds.articulationPoints.stream", empty())),
        ];
        for (what, (gql, ps)) in &calls {
            let free = rows(&s, gql, ps.clone()).await.unwrap();
            let mut limits = s.limits();
            limits.memory = Some(limit);
            s.set_limits(limits);
            let got = rows(&s, gql, ps.clone()).await;
            limits.memory = None;
            s.set_limits(limits);
            let got = got.unwrap_or_else(|e| panic!("{what} under {limit} B: {e}"));
            assert_eq!(first_difference(&free, &got), None, "{what}");
        }
        // Class C: the Laplacian's n² matrix (128 MB) is refused at once.
        let mut limits = s.limits();
        limits.memory = Some(limit);
        s.set_limits(limits);
        let e = rows(
            &s,
            "CALL gds.laplacianMatrix.stream($c)",
            param("c", empty()),
        )
        .await
        .unwrap_err();
        assert_eq!(e.code(), "51N73", "{e}");
        limits.memory = None;
        s.set_limits(limits);
        db.close().await.unwrap();
    });
}

crate::test_support::lpg_test! {
    /// rmp #148: an algorithm run's heap check (`mem_check`) never counts
    /// the bookkeeping of the default stack's `FaultStorage`. Between runs
    /// the test creates, renames, removes and syncs files through the
    /// database's `FaultStorage`, which logs every call, until its call log
    /// holds at least `2 × TOLERANCE` bytes of entries; during each
    /// statement the log keeps no spare capacity
    /// (`FaultStorage::set_tight_log`), so each call the run makes (the
    /// files of its derived graphs) reallocates the log by about
    /// `4 × TOLERANCE` bytes. Label propagation, the clustering coefficient
    /// and Louvain on a seeded random multigraph then pass their heap
    /// check, which they fail when that bookkeeping is counted.
    async fn the_heap_check_never_counts_fault_storage_bookkeeping(ctx) {
        use crate::storage::fault::Call;
        use crate::storage::Storage;
        use crate::test_support::env::Suppress;
        // The cranky accountant and the extreme caps would fail runs
        // whose heap check the test needs.
        ctx.env()
            .suppress(Suppress::Cranky)
            .suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let storage = ctx
            .life
            .storages
            .values()
            .next()
            .cloned()
            .expect("the database's FaultStorage");
        let s = db.session(OWNER, None, None).await.unwrap();
        let (n, m) = (ctx.next_in(8usize..=40), ctx.next_in(8usize..=120));
        random_multigraph(&s, ctx.next_in(0..u64::MAX), n, m).await;
        let scratch = ctx.temp_dir().join("bookkeeping");
        std::fs::create_dir(&scratch).unwrap();
        let (a, b) = (scratch.join("a"), scratch.join("b"));
        let file = storage.create(&a).unwrap();
        let target = 2 * crate::algo::mem_check::TOLERANCE as usize / std::mem::size_of::<Call>();
        let mut created = 0;
        let procs = [
            "gds.labelPropagation.stream",
            "gds.localClusteringCoefficient.stream",
            "gds.louvain.stream",
        ];
        for case in 0..4 {
            // At least `target` entries before the first run, a few
            // more before the others.
            let mut left = target.saturating_sub(storage.calls().len()).max(ctx.next_in(1..=64));
            while left > 0 {
                match ctx.next_in(0..4) {
                    0 => {
                        storage.rename(&a, &b).unwrap();
                        storage.rename(&b, &a).unwrap();
                        left = left.saturating_sub(2);
                    }
                    1 => {
                        storage.sync_dir(&scratch).unwrap();
                        left -= 1;
                    }
                    2 => {
                        file.sync_data().unwrap();
                        left -= 1;
                    }
                    // Each created file keeps a descriptor open in the
                    // double until the test ends: a few only.
                    _ if created < 16 => {
                        created += 1;
                        let c = scratch.join(format!("c{created}"));
                        drop(storage.create(&c).unwrap());
                        storage.remove(&c).unwrap();
                        left = left.saturating_sub(2);
                    }
                    _ => {}
                }
            }
            let proc = *ctx.pick(&procs);
            let config = record(&[("concurrency", int(ctx.next_in(1..=4)))]);
            let before = storage.calls().len();
            storage.set_tight_log(true);
            let got = rows(&s, &format!("CALL {proc}($c)"), param("c", config)).await;
            storage.set_tight_log(false);
            let got = got.unwrap_or_else(|e| panic!("case {case} {proc} (n = {n}, m = {m}): {e}"));
            assert_eq!(got.len(), n, "case {case} {proc}: one row per node");
            // The run made files, so logged calls the check could count.
            let creates = storage.calls()[before..]
                .iter()
                .filter(|c| matches!(c, Call::Create(_)))
                .count();
            assert!(creates > 0, "case {case} {proc}: the statement created no file");
        }
        drop(file);
        storage.sync_dir(&scratch).unwrap();
        drop(s);
        db.close().await.unwrap();
    }
}

/// rmp #196 AC 2: each phase of a run, projection and compute, gives one
/// sample of its time and of its peak reservation to the metric
/// histograms, once per `CALL`; PROFILE credits both phases' figures to
/// the `ProcedureCall` operator only.
#[test]
fn algorithm_phases_appear_as_metrics_and_in_profile() {
    use crate::obs::names::algorithms::{
        COMPUTE_DURATION, COMPUTE_PEAK_BYTES, PROJECTION_DURATION, PROJECTION_PEAK_BYTES,
    };
    use crate::obs::recording::RecordingSink;
    current(async {
        let dir = graph_dir();
        let sink = Arc::new(RecordingSink::default());
        let db = Database::create(
            dir.path(),
            no_flush(),
            CAP,
            OWNER,
            Options::new(Arc::new(AllowAll)).with_metrics(sink.clone()),
        )
        .await
        .expect("create");
        let s = db.session(OWNER, None, None).await.expect("session");
        exec(
            &s,
            "INSERT (a:N)-[:R]->(b:N), (b)-[:R]->(c:N), (c)-[:R]->(a), (c)-[:R]->(:N)",
        )
        .await;
        let base = sink.snapshot();
        for _ in 0..2 {
            let r = rows(&s, "CALL gds.pageRank.stream($c)", param("c", empty()))
                .await
                .unwrap();
            assert_eq!(r.len(), 4);
        }
        let m = sink.snapshot().since(&base);
        for name in [
            PROJECTION_DURATION,
            PROJECTION_PEAK_BYTES,
            COMPUTE_DURATION,
            COMPUTE_PEAK_BYTES,
        ] {
            assert_eq!(m.samples(name).len(), 2, "{name}: {m}");
        }
        assert!(
            m.samples(PROJECTION_PEAK_BYTES).iter().all(|b| *b > 0),
            "the projection reserves memory: {m}"
        );
        assert!(m.samples(PROJECTION_DURATION).iter().all(|t| *t > 0), "{m}");
        assert!(m.samples(COMPUTE_DURATION).iter().all(|t| *t > 0), "{m}");
        // PROFILE.
        let mut stream = s
            .profile("CALL gds.pageRank.stream($c)", param("c", empty()))
            .await
            .unwrap();
        while stream.next().await.unwrap().is_some() {}
        let d = stream.summary().unwrap().profile.clone().unwrap();
        fn walk(d: &crate::query::plan::Description, out: &mut Vec<(String, [u64; 4])>) {
            if let Some(p) = &d.profile {
                out.push((
                    d.name.clone(),
                    [
                        p.algo_projection_ns,
                        p.algo_projection_peak_memory,
                        p.algo_compute_ns,
                        p.algo_compute_peak_memory,
                    ],
                ));
            }
            d.children.iter().for_each(|c| walk(c, out));
        }
        let mut ops = Vec::new();
        walk(&d, &mut ops);
        let call: Vec<_> = ops.iter().filter(|(n, _)| n == "ProcedureCall").collect();
        assert_eq!(call.len(), 1, "{ops:?}");
        let [pns, ppeak, cns, _] = call[0].1;
        assert!(pns > 0 && ppeak > 0 && cns > 0, "{ops:?}");
        assert!(
            ops.iter()
                .filter(|(n, _)| n != "ProcedureCall")
                .all(|(_, f)| *f == [0; 4]),
            "only the call is credited: {ops:?}"
        );
        db.close().await.unwrap();
    });
}

/// rmp #228: a graph of 1 200 nodes where `S` (60 nodes) and `T` (about 40,
/// some also `S`) are rare and `B` holds the rest, with 6 000 edges of types
/// `R` and `X`, half of them at an `S` node, parallel edges and self-loops
/// included, `weight` on every edge and `k` on every node.
fn rare_label_graph() -> crate::test_support::generator::OracleGraph {
    use crate::test_support::generator::{GenEdge, GenNode, OracleGraph};
    use rand::{RngExt, SeedableRng};
    let mut r = rand::rngs::ChaCha8Rng::seed_from_u64(228);
    let n = 1200;
    let nodes = (0..n)
        .map(|i| {
            let mut labels = Vec::new();
            if i % 20 == 0 {
                labels.push("S".to_owned());
            }
            if i % 40 == 0 || i % 97 == 1 {
                labels.push("T".to_owned());
            }
            if labels.is_empty() {
                labels.push("B".to_owned());
            }
            GenNode {
                labels,
                props: vec![
                    ("uid".to_owned(), Value::Int(i as i64)),
                    ("k".to_owned(), Value::Int((i % 7) as i64)),
                ],
            }
        })
        .collect();
    let edges = (0..6000)
        .map(|j| {
            let any = |r: &mut rand::rngs::ChaCha8Rng| r.random_range(0..n);
            let rare = |r: &mut rand::rngs::ChaCha8Rng| 20 * r.random_range(0..n / 20);
            let (src, dst) = match j % 4 {
                0 => (rare(&mut r), rare(&mut r)),
                1 => (rare(&mut r), any(&mut r)),
                2 => (any(&mut r), any(&mut r)),
                _ => {
                    let v = rare(&mut r);
                    (v, v)
                }
            };
            GenEdge {
                directed: true,
                src,
                dst,
                ty: if r.random_bool(0.5) { "R" } else { "X" }.to_owned(),
                props: vec![("weight".to_owned(), Value::Float(r.random::<f64>()))],
            }
        })
        .collect();
    OracleGraph {
        nodes,
        edges,
        directed: true,
    }
}

/// rmp #228 AC 1: a projection of rare labels reads its nodes through the
/// label lookup index (the label path) and its arrays equal the in-memory
/// oracle's and the 16-worker build's ([`project`] asserts both), with a
/// type filter, edge and node properties, labels and types kept, one label
/// or two (a node with both read once); a common label takes the scan.
/// PageRank and WCC rows on the rare label are the same with the label
/// path and, after the node lookup index is dropped, with the scan, at
/// `concurrency` 1 and 16.
#[test]
fn a_rare_label_projection_reads_its_nodes_by_label_and_equals_the_scan() {
    current(async {
        let (_d, db, s) = new_db(CAP).await;
        let files = tempfile::tempdir().expect("a directory for the CSV files");
        crate::test_support::generator::write_oracle(files.path(), &rare_label_graph());
        crate::test_support::generator::load_oracle(&s, files.path()).await;
        let strings = |xs: &[&str]| Some(xs.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>());
        for (labels, types, label_path) in [
            (strings(&["S"]), strings(&["R"]), true),
            (strings(&["S", "T"]), None, true),
            (strings(&["B"]), strings(&["R", "X"]), false),
        ] {
            for orientation in [Orientation::Natural, Orientation::Undirected] {
                let spec = Spec {
                    labels: labels.clone(),
                    types: types.clone(),
                    edge_props: vec!["weight".into()],
                    node_props: vec!["k".into()],
                    edge_types: true,
                    node_labels: true,
                    ..Spec::default()
                };
                let p = project(&db, &s, spec, orientation).await;
                assert_eq!(
                    *p.label_path.lock().unwrap(),
                    Some(label_path),
                    "{labels:?} {types:?}"
                );
                assert!(p.out.lock().unwrap().as_ref().unwrap().node_count() > 0);
            }
        }
        let calls = |c: i64| {
            [
                (
                    "gds.pageRank.stream",
                    record(&[
                        ("nodeLabels", txt("S")),
                        ("relationshipTypes", txt("R")),
                        ("relationshipWeightProperty", txt("weight")),
                        ("concurrency", int(c)),
                    ]),
                ),
                (
                    "gds.wcc.stream",
                    record(&[("nodeLabels", txt("S")), ("concurrency", int(c))]),
                ),
            ]
        };
        let mut by_label = Vec::new();
        for c in [1, 16] {
            for (proc, config) in calls(c) {
                by_label.push(
                    rows(&s, &format!("CALL {proc}($c)"), param("c", config))
                        .await
                        .unwrap(),
                );
            }
        }
        s.drop_index("/public/lpg", crate::catalog::DEFAULT_LOOKUP_IDS[0])
            .await
            .unwrap();
        let spec = Spec {
            labels: strings(&["S"]),
            ..Spec::default()
        };
        let p = project(&db, &s, spec, Orientation::Natural).await;
        assert_eq!(
            *p.label_path.lock().unwrap(),
            Some(false),
            "no lookup index: the scan"
        );
        let mut by_scan = Vec::new();
        for c in [1, 16] {
            for (proc, config) in calls(c) {
                by_scan.push(
                    rows(&s, &format!("CALL {proc}($c)"), param("c", config))
                        .await
                        .unwrap(),
                );
            }
        }
        assert!(by_label.iter().all(|r| !r.is_empty()));
        assert_eq!(
            by_label, by_scan,
            "rows with the label path and with the scan"
        );
        assert_eq!(by_label[0], by_label[2], "PageRank at concurrency 1 and 16");
        assert_eq!(by_label[1], by_label[3], "WCC at concurrency 1 and 16");
        db.close().await.unwrap();
    });
}
