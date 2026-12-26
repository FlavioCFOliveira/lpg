//! Tests of the memory and the status checks of the similarity, path,
//! random-walk and link-prediction entries (rmp #416, #417, #418): what
//! K-nearest neighbours and Yen's paths hold stays within the transaction's
//! memory limit whatever `topK` and `k` are, `randomJoins` of any size gives
//! the lists its draws give, and every loop whose length depends on the data
//! or on a setting checks the statement's status.
//!
//! Every run under test also checks its heap against its own reservations
//! ([`super::mem_check`]), so memory a run does not charge fails it.

use std::collections::{BTreeSet, BinaryHeap};
use std::time::{Duration, Instant};

use rand::RngExt;

use super::centrality::Brandes;
use super::config::{Def, Key, Ty};
use super::kernels::{self, MinScored, Tree};
use super::matching::{extend_cliques, nested_lists};
use super::mem_check::RECORD;
use super::paths::{filtered_dijkstra, negative_cycles, reweighted_dijkstra};
use super::projection::{DiskProjection, Ix, with_projection};
use super::sched::Pace;
use super::tests_paths::{call_text, int, txt};
use super::{AlgoMode, Entry, OutRows, Output, Run};
use crate::proc::{Body, Parameter, ReadContext, ReadProcedure, Rows, Signature};
use crate::sync::Arc;
use crate::sync::atomic::{AtomicU64, Ordering};
use crate::test_support::algo::{AllowAll, drain, record, rows, with};
use crate::test_support::generator::{GenEdge, GenNode, OracleGraph, load_oracle, write_oracle};
use crate::test_support::{OWNER, graph_dir, lpg_test, no_flush};
use crate::types::Value;
use crate::{Database, Error, Limits, Options, Parameters, Session, TransactionOptions};

/// The memory cap of these databases.
const CAP: u64 = 64 << 20;

/// What a statement may hold beyond the transaction's memory limit (TS-08,
/// "Allowance of a statement").
const ALLOWANCE: u64 = 8 << 20;

/// How long a stopped statement may go on.
const STOPPED_WITHIN: Duration = Duration::from_secs(1);

fn current<F: std::future::Future<Output = ()>>(f: F) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a runtime")
        .block_on(f);
}

/// An edge: source, target and weight.
type Edge = (usize, usize, f64);

/// A database with nodes `(:V {uid: i, x: xs[i]})` and `edges`, all of type
/// `E`.
struct Lab {
    _dir: tempfile::TempDir,
    db: Database,
    s: Session,
    /// The nodes in dense-index order: element identifier, `uid` and `x`.
    nodes: Vec<(u64, usize, f64)>,
    /// The procedures registered by [`Lab::probe`].
    probes: AtomicU64,
}

impl Lab {
    /// The database, with edges of weight -1.
    async fn new(xs: &[f64], edges: &[(usize, usize)]) -> Lab {
        Lab::weighing(xs, edges, -1.0).await
    }

    /// The database, with edges of weight `weight`.
    async fn weighing(xs: &[f64], edges: &[(usize, usize)], weight: f64) -> Lab {
        let edges: Vec<Edge> = edges.iter().map(|(a, b)| (*a, *b, weight)).collect();
        Lab::weighted(xs, &edges).await
    }

    /// The database, with a weight per edge.
    async fn weighted(xs: &[f64], edges: &[Edge]) -> Lab {
        let g = OracleGraph {
            nodes: xs
                .iter()
                .enumerate()
                .map(|(i, x)| GenNode {
                    labels: vec!["V".to_owned()],
                    props: vec![
                        ("uid".to_owned(), int(i as i64)),
                        ("x".to_owned(), Value::Float(*x)),
                    ],
                })
                .collect(),
            edges: edges
                .iter()
                .map(|(src, dst, weight)| GenEdge {
                    directed: true,
                    src: *src,
                    dst: *dst,
                    ty: "E".to_owned(),
                    props: vec![("weight".to_owned(), Value::Float(*weight))],
                })
                .collect(),
            directed: true,
        };
        let dir = graph_dir();
        let options = Options::new(std::sync::Arc::new(AllowAll));
        let db = Database::create(dir.path(), no_flush(), CAP, OWNER, options)
            .await
            .expect("create");
        let s = db.session(OWNER, None, None).await.expect("session");
        let files = tempfile::tempdir().expect("a directory for the CSV files");
        write_oracle(files.path(), &g);
        load_oracle(&s, files.path()).await;
        let mut nodes: Vec<(u64, usize, f64)> =
            rows(&s, "MATCH (n:V) RETURN n, n.uid, n.x", Parameters::new())
                .await
                .expect("the nodes")
                .iter()
                .map(|r| match (&r[0], &r[1], &r[2]) {
                    (Value::Node(id), Value::Int(u), Value::Float(x)) => (*id, *u as usize, *x),
                    other => panic!("not a node of the graph: {other:?}"),
                })
                .collect();
        nodes.sort_unstable_by_key(|n| n.0);
        Lab {
            _dir: dir,
            db,
            s,
            nodes,
            probes: AtomicU64::new(0),
        }
    }

    /// The node of uid `uid`.
    fn node(&self, uid: usize) -> Value {
        let found = self.nodes.iter().find(|n| n.1 == uid).expect("a node");
        Value::Node(found.0)
    }

    /// The uid of the node that a row names by a value or an identifier.
    fn uid(&self, v: &Value) -> usize {
        let id = match v {
            Value::Node(id) => *id,
            Value::Int(id) => id.cast_unsigned(),
            other => panic!("not a node: {other:?}"),
        };
        self.nodes.iter().find(|n| n.0 == id).expect("a node").1
    }

    /// The outcome of `proc` in a transaction with `limits`.
    async fn call(
        &self,
        proc: &str,
        config: &Value,
        limits: Limits,
    ) -> Result<Vec<Vec<Value>>, Error> {
        self.execute(call_text(proc, &[], config), limits).await
    }

    /// The outcome of a statement in a transaction with `limits`.
    async fn execute(
        &self,
        (text, ps): (String, Parameters),
        limits: Limits,
    ) -> Result<Vec<Vec<Value>>, Error> {
        let options = TransactionOptions {
            limits: Some(limits),
            ..TransactionOptions::default()
        };
        let tx = self.s.begin(options).await.expect("a transaction");
        let r = match tx.execute(&text, ps).await {
            Ok(st) => drain(st).await,
            Err(e) => Err(e),
        };
        // A stopped transaction may refuse it.
        let _ = tx.rollback().await;
        r
    }

    /// As [`Lab::call`] under a memory limit of `limit` bytes; the peak
    /// heap of the run stays within it and [`ALLOWANCE`].
    async fn bounded(
        &self,
        proc: &str,
        config: &Value,
        limit: u64,
    ) -> Result<Vec<Vec<Value>>, Error> {
        self.bounded_args(proc, &[], config, limit).await
    }

    /// As [`Lab::bounded`], with positional arguments.
    async fn bounded_args(
        &self,
        proc: &str,
        args: &[Value],
        config: &Value,
        limit: u64,
    ) -> Result<Vec<Vec<Value>>, Error> {
        *RECORD.lock().expect("the record") = Some(Vec::new());
        let limits = Limits {
            memory: Some(limit),
            time: Some(Duration::from_secs(60)),
            ..Limits::default()
        };
        let r = self.execute(call_text(proc, args, config), limits).await;
        let runs = RECORD.lock().expect("the record").take();
        let heap = runs.iter().flatten().map(|f| f.heap).max();
        let heap = heap.expect("the run's figures");
        eprintln!("{proc}: peak heap {heap} B under a limit of {limit} B");
        assert!(heap <= limit + ALLOWANCE, "{proc}: peak heap {heap} B");
        r
    }

    /// Registers a procedure that runs `proc` with `args` ([`Probe`]) and
    /// returns the statement that calls it.
    fn probe(&self, proc: &str, args: Vec<Value>, seen: &Arc<AtomicU64>) -> String {
        let k = self.probes.fetch_add(1, Ordering::Relaxed);
        let name = format!("t.checks_{k}");
        let probe = Probe {
            proc: proc.to_owned(),
            args,
            seen: seen.clone(),
        };
        self.db
            .register_procedure(
                Signature::new(&name, vec![], &["x"]),
                std::sync::Arc::new(probe),
            )
            .expect("a new procedure");
        format!("CALL {name}()")
    }

    /// The status checks that one run of `proc` with `args` makes.
    async fn checks(&self, proc: &str, args: Vec<Value>) -> u64 {
        let seen = Arc::new(AtomicU64::new(0));
        let text = self.probe(proc, args, &seen);
        rows(&self.s, &text, Parameters::new())
            .await
            .unwrap_or_else(|e| panic!("{proc}: {e}"));
        let n = seen.load(Ordering::Relaxed);
        eprintln!("{proc}: {n} status checks");
        n
    }
}

/// A procedure that runs the routine `proc` with a status check that only
/// counts its calls.
struct Probe {
    proc: String,
    args: Vec<Value>,
    seen: Arc<AtomicU64>,
}

impl ReadProcedure for Probe {
    fn call(&self, cx: &mut ReadContext<'_>, _: &[Value]) -> Result<Rows, Error> {
        let seen = self.seen.clone();
        let before = cx.st.check.replace(Arc::new(move |_| {
            seen.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }));
        let entry = super::ENTRIES.iter().find(|e| e.stream == self.proc);
        let r = match entry {
            Some(e) => super::invoke(e, AlgoMode::Stream, cx, &self.args).map(|_| ()),
            None => {
                let function = super::functions::routines()
                    .into_iter()
                    .find(|r| r.sig.name == self.proc);
                match function.map(|r| r.body) {
                    Some(Body::Gds(f)) => f.call(cx, &self.args).map(|_| ()),
                    _ => panic!("{} is not a function of the family", self.proc),
                }
            }
        };
        cx.st.check = before;
        r?;
        Ok(Box::new(std::iter::empty()))
    }
}

/// The entries of these tests: parallel, with edge weights.
const WEIGHTED: Entry = Entry {
    keys: &[Key::new("relationshipWeightProperty", Ty::Str, Def::Absent)],
    parallel: true,
    edge_props: &["relationshipWeightProperty"],
    ..Entry::BASE
};

/// A procedure that runs an entry of these tests with the configuration
/// given.
struct Runs(&'static Entry);

impl ReadProcedure for Runs {
    fn call(&self, cx: &mut ReadContext<'_>, args: &[Value]) -> Result<Rows, Error> {
        super::invoke(self.0, AlgoMode::Stream, cx, args)
    }
}

impl Lab {
    /// Registers entry `e` as a procedure of its name.
    fn register(&self, e: &'static Entry) {
        let sig = Signature::new(e.stream, vec![Parameter::new("c")], &["x"]);
        self.db
            .register_procedure(sig, std::sync::Arc::new(Runs(e)))
            .expect("a new procedure");
    }
}

/// A kNN configuration over the property `x`.
fn knn_config(k: usize, joins: i64, workers: i64) -> Value {
    record(&[
        ("nodeProperties", txt("x")),
        ("topK", int(k as i64)),
        ("randomJoins", int(joins)),
        ("concurrency", int(workers)),
    ])
}

/// The similarity of two numbers (GDS's metric of a scalar property).
fn alike(a: f64, b: f64) -> f64 {
    1.0 / (1.0 + (a - b).abs())
}

/// The exact `k` nearest neighbours: `(node, neighbour, similarity)` by
/// dense index, ties to the lower index.
fn exact(xs: &[f64], k: usize) -> Vec<(usize, usize, f64)> {
    let mut out = Vec::new();
    for v in 0..xs.len() {
        let mut l: Vec<(usize, f64)> = (0..xs.len())
            .filter(|u| *u != v)
            .map(|u| (u, alike(xs[v], xs[u])))
            .collect();
        l.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        out.extend(l.into_iter().take(k).map(|(u, s)| (v, u, s)));
    }
    out
}

/// A neighbour of [`reference_knn`]: index, similarity, whether it is new.
type Near = (usize, f64, bool);

fn insert(l: &mut Vec<Near>, k: usize, id: usize, s: f64, force: bool) -> bool {
    if l.iter().any(|x| x.0 == id) {
        return false;
    }
    let at = l.iter().position(|x| s > x.1 || (s == x.1 && id < x.0));
    match at.unwrap_or(l.len()) {
        at if at < k => {
            l.insert(at, (id, s, true));
            l.truncate(k);
            true
        }
        _ if force && l.last().is_some_and(|x| x.1 == s) => {
            l.pop();
            l.push((id, s, true));
            true
        }
        _ => false,
    }
}

fn draw(g: &mut rand::rngs::ChaCha8Rng, from: &[usize], count: usize) -> Vec<usize> {
    let mut pool = from.to_vec();
    let count = count.min(pool.len());
    for i in 0..count {
        let j = g.random_range(i..pool.len());
        pool.swap(i, j);
    }
    pool.truncate(count);
    pool
}

/// ALG-106 as lpg ran it at `2bf311e`, before rmp #418: no bound on `topK`
/// or `randomJoins`, and every proposal of a round listed before the first
/// is applied. The defaults of the other settings, but `perturbation`.
fn reference_knn(
    xs: &[f64],
    k: usize,
    joins: usize,
    seed: u64,
    perturbation: f64,
) -> Vec<(usize, usize, f64)> {
    let n = xs.len();
    let size = super::sched::block_size(n);
    let blocks = n.div_ceil(size);
    let mut gens: Vec<_> = (0..blocks).map(|b| super::sched::rng(seed, b)).collect();
    let mut perturb = super::sched::rng(seed, blocks);
    let rho = ((0.5 * k as f64) as usize).max(1);
    let mut lists: Vec<Vec<Near>> = vec![Vec::new(); n];
    for v in 0..n {
        let rest: Vec<usize> = (0..n).filter(|t| *t != v).collect();
        for t in draw(&mut gens[v / size], &rest, k) {
            insert(&mut lists[v], k, t, alike(xs[v], xs[t]), false);
        }
    }
    for _ in 0..100 {
        let (mut old, mut new) = (vec![Vec::new(); n], vec![Vec::new(); n]);
        for v in 0..n {
            let l = &mut lists[v];
            let fresh: Vec<usize> = (0..l.len()).filter(|i| l[*i].2).collect();
            old[v] = l.iter().filter(|x| !x.2).map(|x| x.0).collect();
            for i in draw(&mut gens[v / size], &fresh, rho) {
                new[v].push(l[i].0);
                l[i].2 = false;
            }
        }
        let holders = |of: &[Vec<usize>]| {
            let mut out = vec![Vec::new(); n];
            for (v, l) in of.iter().enumerate() {
                for u in l {
                    out[*u].push(v);
                }
            }
            out
        };
        let (old_rev, new_rev) = (holders(&old), holders(&new));
        let mut proposals = Vec::new();
        for v in 0..n {
            let g = &mut gens[v / size];
            for (l, rev) in [(&mut old[v], &old_rev[v]), (&mut new[v], &new_rev[v])] {
                for u in draw(g, rev, rho) {
                    if !l.contains(&u) {
                        l.push(u);
                    }
                }
            }
            for (i, a) in new[v].iter().enumerate() {
                let olds = old[v].iter().filter(|b| *b != a);
                for b in new[v][i + 1..].iter().chain(olds) {
                    proposals.extend([(*a, *b), (*b, *a)]);
                }
            }
            for _ in 0..joins {
                let u = g.random_range(0..n);
                if u != v {
                    proposals.push((v, u));
                }
            }
        }
        let mut updates = 0;
        for (a, b) in proposals {
            let force = perturbation > 0.0 && perturb.random::<f64>() < perturbation;
            if insert(&mut lists[a], k, b, alike(xs[a], xs[b]), force) {
                updates += 1;
            }
        }
        if f64::from(updates) < 0.001 * k as f64 * n as f64 {
            break;
        }
    }
    let rows = lists.iter().enumerate();
    rows.flat_map(|(v, l)| l.iter().map(move |x| (v, x.0, x.1)))
        .collect()
}

impl Lab {
    /// The rows of a kNN run, nodes by dense index.
    fn neighbours(&self, rows: &[Vec<Value>]) -> Vec<(usize, usize, f64)> {
        let index = |v: &Value| match v {
            Value::Int(id) => self
                .nodes
                .binary_search_by_key(&id.cast_unsigned(), |n| n.0)
                .expect("a node"),
            other => panic!("not an identifier: {other:?}"),
        };
        rows.iter()
            .map(|r| match r[2] {
                Value::Float(s) => (index(&r[0]), index(&r[1]), s),
                ref other => panic!("not a similarity: {other:?}"),
            })
            .collect()
    }
}

lpg_test! {
    /// rmp #418: kNN gives the rows it gave before its settings were
    /// bounded, for one seed, at 1 and at 4 workers, `topK` and
    /// `randomJoins` above the number of nodes included.
    fn knn_equals_its_unbounded_form(ctx) {
        let mut g = ctx.stream("graphs");
        let cases: Vec<(Vec<f64>, usize, usize, u64, f64)> = (0..12)
            .map(|i| {
                let n = g.random_range(2..=150);
                // Few values, so that similarities tie.
                let xs = (0..n).map(|_| f64::from(g.random_range(0..60))).collect();
                let k = if i % 3 == 0 { g.random_range(1..=2 * n) } else { g.random_range(1..=10) };
                let joins = [0, 10, n - 1, n, 3 * n, 30 * n][i % 6];
                let perturbation = if i % 4 == 3 { 0.5 } else { 0.0 };
                (xs, k, joins, g.random(), perturbation)
            })
            .collect();
        current(async {
            for (xs, k, joins, seed, perturbation) in cases {
                let lab = Lab::new(&xs, &[]).await;
                // By dense index, as the generators are used.
                let by_index: Vec<f64> = lab.nodes.iter().map(|n| n.2).collect();
                let seed = seed >> 1;
                let want = reference_knn(&by_index, k, joins, seed, perturbation);
                for workers in [1, 4] {
                    let c = knn_config(k, joins as i64, workers);
                    let c = with(&c, "randomSeed", int(seed.cast_signed()));
                    let c = with(&c, "perturbationRate", Value::Float(perturbation));
                    let got = lab.call("gds.knn.stream", &c, Limits::default()).await;
                    let got = lab.neighbours(&got.expect("kNN"));
                    assert_eq!(
                        got, want,
                        "n {}, topK {k}, randomJoins {joins}, {workers} workers", xs.len()
                    );
                }
                lab.db.close().await.unwrap();
            }
        });
    }
}

lpg_test! {
    /// rmp #418: where the draws would reach every target, each target is
    /// proposed once, and the lists are the exact nearest neighbours.
    fn knn_with_huge_random_joins_is_exact(ctx) {
        let mut g = ctx.stream("graphs");
        let xs: Vec<f64> = (0..50).map(|_| f64::from(g.random_range(0..100))).collect();
        current(async {
            let lab = Lab::new(&xs, &[]).await;
            let by_index: Vec<f64> = lab.nodes.iter().map(|n| n.2).collect();
            let want = exact(&by_index, 5);
            for joins in [1_000_000_000, i64::MAX] {
                for workers in [1, 4] {
                    let c = knn_config(5, joins, workers);
                    let got = lab.bounded("gds.knn.stream", &c, 8 << 20).await;
                    assert_eq!(lab.neighbours(&got.expect("kNN")), want, "{joins}");
                }
            }
            lab.db.close().await.unwrap();
        });
    }
}

/// rmp #418: with a `topK` of every other node, the proposals of a round stay
/// within the memory reserved for them, and the lists are complete.
#[test]
fn knn_with_a_large_top_k_stays_within_the_memory_limit() {
    const N: usize = 240;
    current(async {
        let xs: Vec<f64> = (0..N).map(|i| (i * i % 101) as f64).collect();
        let lab = Lab::new(&xs, &[]).await;
        let by_index: Vec<f64> = lab.nodes.iter().map(|n| n.2).collect();
        let want = exact(&by_index, N - 1);
        for workers in [1, 4] {
            let c = knn_config(N, 10, workers);
            let got = lab.bounded("gds.knn.stream", &c, 8 << 20).await;
            assert_eq!(lab.neighbours(&got.expect("kNN")), want);
        }
        lab.db.close().await.unwrap();
    });
}

/// rmp #416: Yen's paths on a ladder of 60 layers, which has 2^58 paths of
/// equal cost, end with 51N72 or 51N73 for a `k` without bound, within the
/// memory limit; a small `k` gives that many distinct paths.
#[test]
fn yens_with_a_huge_k_is_refused_within_the_memory_limit() {
    const LAYERS: usize = 60;
    current(async {
        let mut edges = Vec::new();
        for layer in 0..LAYERS - 1 {
            for (a, b) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                edges.push((2 * layer + a, 2 * layer + 2 + b));
            }
        }
        let lab = Lab::new(&[0.0; 2 * LAYERS], &edges).await;
        let config = |k: i64| {
            record(&[
                ("sourceNode", lab.node(0)),
                ("targetNode", lab.node(2 * LAYERS - 2)),
                ("k", int(k)),
            ])
        };
        let proc = "gds.shortestPath.yens.stream";
        let few = lab.bounded(proc, &config(100), 8 << 20).await.unwrap();
        assert_eq!(few.len(), 100);
        let column = super::ENTRIES
            .iter()
            .find(|e| e.stream == proc)
            .and_then(|e| e.stream_columns.iter().position(|c| *c == "nodeIds"))
            .expect("the column nodeIds");
        for (i, row) in few.iter().enumerate() {
            assert!(few[..i].iter().all(|r| r[column] != row[column]), "row {i}");
        }
        for k in [1_000_000_000, i64::MAX] {
            let e = lab.bounded(proc, &config(k), 8 << 20).await.unwrap_err();
            assert!(["51N72", "51N73"].contains(&e.code()), "k {k}: {e}");
        }
        lab.db.close().await.unwrap();
    });
}

/// rmp #417: loops inside a block or a kernel check the status as they go.
/// The bounds are below the checks that the work of each loop gives, and
/// above those made between blocks and steps alone.
#[test]
fn loops_check_the_status_as_they_go() {
    current(async {
        // Every source compares every target: 2 000 sources in 63 blocks,
        // vectors of 20 targets.
        let edges: Vec<(usize, usize)> = (0..2_000)
            .flat_map(|v| (1..=20).map(move |i| (v, (v + i * (1 + v % 5)) % 2_000)))
            .collect();
        let lab = Lab::new(&[0.0; 2_000], &edges).await;
        let n = lab.checks("gds.nodeSimilarity.stream", vec![record(&[])]);
        assert!(n.await >= 500, "node similarity");
        lab.db.close().await.unwrap();

        // The merge of about 240 * 16 000 proposals in lists of 239.
        let xs: Vec<f64> = (0..240).map(|i| (i * i % 101) as f64).collect();
        let lab = Lab::new(&xs, &[]).await;
        let n = lab.checks("gds.knn.stream", vec![knn_config(240, 10, 4)]);
        assert!(n.await >= 4_000, "the merge of kNN");
        lab.db.close().await.unwrap();

        // A path whose edges go down, without a cycle: many passes.
        let down: Vec<(usize, usize)> = (1..1_500).map(|i| (i, i - 1)).collect();
        let lab = Lab::new(&[0.0; 1_500], &down).await;
        let c = record(&[
            ("sourceNode", lab.node(1_499)),
            ("relationshipWeightProperty", txt("weight")),
        ]);
        let n = lab.checks("gds.findNegativeCycle.stream", vec![c]);
        assert!(n.await >= 200, "negative cycle");
        lab.db.close().await.unwrap();

        // 200 * 200 rows of the matrix.
        let edges: Vec<(usize, usize)> = (1..200).map(|i| (i - 1, i)).collect();
        let lab = Lab::new(&[0.0; 200], &edges).await;
        let n = lab.checks("gds.floydWarshall.stream", vec![record(&[])]);
        assert!(n.await >= 70, "Floyd-Warshall");
        lab.db.close().await.unwrap();

        // A ladder of 14 layers: 2^12 shortest paths, no deeper than 13.
        let edges: Vec<(usize, usize)> = (0..26)
            .flat_map(|v| [(v, v - v % 2 + 2), (v, v - v % 2 + 3)])
            .collect();
        let lab = Lab::new(&[0.0; 28], &edges).await;
        let c = record(&[("sourceNode", lab.node(0)), ("targetNode", lab.node(26))]);
        let proc = super::ENTRIES
            .iter()
            .find(|e| e.algs.contains(&28))
            .expect("ALG-028")
            .stream;
        let n = lab.checks(proc, vec![c]);
        assert!(n.await >= 10, "all shortest paths");
        lab.db.close().await.unwrap();

        // One walk of 2 000 steps, each with a choice of 4 000 edges, against
        // a walk of one step.
        let edges: Vec<(usize, usize)> = (0..8_000).map(|i| (i % 2, 1 - i % 2)).collect();
        let lab = Lab::new(&[0.0; 2], &edges).await;
        let c = record(&[
            ("sourceNodes", Value::List(vec![lab.node(0)].into())),
            ("walkLength", int(2)),
            ("walksPerNode", int(1)),
        ]);
        let proc = "gds.randomWalk.stream";
        let short = lab.checks(proc, vec![c.clone()]).await;
        let long = lab.checks(proc, vec![with(&c, "walkLength", int(2_000))]);
        assert!(long.await >= short + 20, "one walk");
        lab.db.close().await.unwrap();

        // Two nodes with 3 000 common neighbours, each read for its degree.
        let edges: Vec<(usize, usize)> = (2..3_002).flat_map(|v| [(0, v), (1, v)]).collect();
        let lab = Lab::new(&[0.0; 3_002], &edges).await;
        let args = vec![lab.node(0), lab.node(1), Value::Null];
        let n = lab.checks("gds.linkprediction.adamicAdar", args);
        assert!(n.await >= 5, "link prediction");
        lab.db.close().await.unwrap();
    });
}

/// The length of the list, or the identifiers of the path, in `v`.
fn length(v: &Value) -> usize {
    match v {
        Value::List(l) => l.len(),
        Value::Path(p) => p.len(),
        other => panic!("neither a list nor a path: {other:?}"),
    }
}

/// The edges of a path over `n` nodes.
fn chain(n: usize) -> Vec<(usize, usize)> {
    (1..n).map(|i| (i - 1, i)).collect()
}

/// rmp #416: a random walk of 50 000 nodes, whose lists, path and encoding
/// take several times its nodes and edges, stays within what the run
/// reserves; one of 500 000 nodes is refused.
#[test]
fn a_long_random_walk_stays_within_the_memory_limit() {
    const LENGTH: usize = 50_000;
    current(async {
        let lab = Lab::new(&[0.0; 2], &[(0, 1), (1, 0)]).await;
        let proc = "gds.randomWalk.stream";
        let config = |length: usize, workers: i64| {
            record(&[
                ("walkLength", int(length as i64)),
                ("walksPerNode", int(2)),
                ("concurrency", int(workers)),
            ])
        };
        for workers in [1, 4] {
            let c = config(LENGTH, workers);
            let got = lab.bounded(proc, &c, 40 << 20).await.expect("the walks");
            assert_eq!(got.len(), 4, "two walks per node");
            for row in &got {
                assert_eq!(length(&row[0]), LENGTH);
                assert_eq!(length(&row[1]), 2 * LENGTH - 1);
            }
            let c = config(10 * LENGTH, workers);
            let e = lab.bounded(proc, &c, 40 << 20).await.unwrap_err();
            assert!(["51N72", "51N73"].contains(&e.code()), "{e}");
        }
        lab.db.close().await.unwrap();
    });
}

/// rmp #416: node similarity where every pair of 400 nodes is a result: the
/// lists of each source, the pairs of all and their similarities are
/// reserved.
#[test]
fn the_pairs_of_node_similarity_stay_within_the_memory_limit() {
    const N: usize = 400;
    current(async {
        // Every node but the last points to the last.
        let edges: Vec<(usize, usize)> = (0..N).map(|v| (v, N)).collect();
        let lab = Lab::new(&[0.0; N + 1], &edges).await;
        let proc = "gds.nodeSimilarity.stream";
        let all = N * (N - 1);
        for workers in [1, 4] {
            let c = record(&[("topK", int(1_000)), ("concurrency", int(workers))]);
            let got = lab.bounded(proc, &c, 16 << 20).await.expect("the pairs");
            assert_eq!(got.len(), all);
            for (n, want) in [(all - 1, all - 1), (10, 10), (2 * all, all)] {
                let c = with(&c, "topN", int(n as i64));
                let top = lab.bounded(proc, &c, 16 << 20).await.expect("the pairs");
                // All similarities are 1, so the order is by source, then
                // target: that of the rows without `topN`.
                assert_eq!(top, got[..want], "topN {n}");
            }
        }
        lab.db.close().await.unwrap();
    });
}

/// rmp #416: one path of 20 000 nodes, whose row takes about ten times its
/// nodes and edges, is reserved by every entry that returns paths.
#[test]
fn a_long_path_stays_within_the_memory_limit() {
    const N: usize = 20_000;
    const LIMIT: u64 = 24 << 20;
    current(async {
        let lab = Lab::new(&vec![0.0; N], &chain(N)).await;
        let ends = [("sourceNode", lab.node(0)), ("targetNode", lab.node(N - 1))];
        let pair = record(&ends);
        let place = with(&pair, "latitudeProperty", txt("x"));
        let place = with(&place, "longitudeProperty", txt("x"));
        for (proc, config) in [
            ("gds.unweightedShortestPaths.stream", &pair),
            ("gds.shortestPath.dijkstra.stream", &pair),
            ("gds.bidirectionalDijkstra.stream", &pair),
            ("gds.shortestPath.astar.stream", &place),
            ("gds.allShortestPathsBetweenNodes.stream", &pair),
            ("gds.shortestPath.yens.stream", &with(&pair, "k", int(1))),
        ] {
            let got = lab.bounded(proc, config, LIMIT).await;
            let got = got.unwrap_or_else(|e| panic!("{proc}: {e}"));
            assert_eq!(got.len(), 1, "{proc}");
            assert_eq!(got[0][3], Value::Float((N - 1) as f64), "{proc}");
            assert_eq!(length(&got[0][4]), N, "{proc}");
            assert_eq!(length(&got[0][6]), 2 * N - 1, "{proc}");
        }
        // The paths without costs, whose stacks hold the edges to follow.
        let any = Value::List(Vec::new().into());
        let args = [lab.node(0), lab.node(N - 1), any.clone(), int(-1)];
        let simple = "algo.all_simple_paths";
        let got = lab.bounded_args(simple, &args, &record(&[]), LIMIT).await;
        let got = got.expect("the simple path");
        assert_eq!(got.len(), 1);
        assert_eq!(length(&got[0][0]), 2 * N - 1);
        lab.db.close().await.unwrap();
    });
}

/// rmp #416: `path.expand` on a dense graph keeps the edges to follow of
/// every node of its trail, and they are reserved.
#[test]
fn the_stack_of_a_path_expansion_stays_within_the_memory_limit() {
    const PARALLEL: usize = 300;
    const HOPS: usize = 100;
    current(async {
        // A path of 101 nodes; from each, 300 more edges to a leaf of its
        // own: one leaf for all has its 30 000 edges read at every visit.
        let mut edges = Vec::new();
        for v in 0..HOPS {
            edges.push((v, v + 1));
            edges.extend(std::iter::repeat_n((v, HOPS + 1 + v), PARALLEL));
        }
        let lab = Lab::new(&[0.0; 2 * HOPS + 1], &edges).await;
        let c = record(&[
            ("start", Value::List(vec![lab.node(0)].into())),
            ("relationships", Value::List(vec![txt("E>")].into())),
            ("labels", Value::List(Vec::new().into())),
            ("minHops", int(HOPS as i64)),
            ("maxHops", int(HOPS as i64)),
        ]);
        let got = lab.bounded("gds.pathExpand.stream", &c, 8 << 20).await;
        let got = got.expect("the trails");
        // The path itself, and its last step replaced by each edge to the leaf.
        assert_eq!(got.len(), PARALLEL + 1);
        lab.db.close().await.unwrap();
    });
}

/// rmp #416: the row that lists every node reached, for each traversal that
/// returns one.
#[test]
fn a_long_list_of_nodes_stays_within_the_memory_limit() {
    const LEAVES: usize = 20_000;
    const LIMIT: u64 = 24 << 20;
    current(async {
        let edges: Vec<(usize, usize)> = (1..=LEAVES).map(|v| (0, v)).collect();
        let lab = Lab::new(&vec![0.0; LEAVES + 1], &edges).await;
        let none = record(&[]);
        let from = record(&[("sourceNode", lab.node(0))]);
        let hub = [lab.node(0)];
        let hop = [lab.node(0), Value::List(Vec::new().into()), int(1)];
        for (proc, args, config, column, want) in [
            ("gds.bfs.stream", &[][..], &from, 1, LEAVES + 1),
            ("gds.dfs.stream", &[], &from, 1, LEAVES + 1),
            ("graph_util.descendants", &hub, &none, 0, LEAVES),
            ("neighbors.by_hop", &hop, &none, 0, LEAVES),
        ] {
            let got = lab.bounded_args(proc, args, config, LIMIT).await;
            let got = got.unwrap_or_else(|e| panic!("{proc}: {e}"));
            assert_eq!(length(&got[0][column]), want, "{proc}");
        }
        lab.db.close().await.unwrap();
    });
}

/// rmp #416: reachability and dominators on a complete graph of 400 nodes
/// hold O(N), not O(E) as petgraph's functions do.
#[test]
fn a_dense_graph_takes_no_memory_per_edge() {
    const N: usize = 400;
    current(async {
        let edges: Vec<(usize, usize)> = (0..N)
            .flat_map(|a| (0..N).filter(move |b| a != *b).map(move |b| (a, b)))
            .collect();
        // One node more, without edges: the search visits all the others.
        let lab = Lab::new(&[0.0; N + 1], &edges).await;
        let c = record(&[("sourceNode", lab.node(0)), ("targetNode", lab.node(N))]);
        let got = lab.bounded("gds.hasPathConnecting.stream", &c, 16 << 20);
        assert_eq!(got.await.expect("009")[0][2], Value::Bool(false));
        let c = record(&[("sourceNode", lab.node(0))]);
        let got = lab.bounded("gds.dominatorsSimpleFast.stream", &c, 16 << 20);
        let got = got.await.expect("011");
        assert_eq!(got.len(), N);
        let root = match lab.node(0) {
            Value::Node(id) => int(id.cast_signed()),
            other => panic!("not a node: {other:?}"),
        };
        for row in &got {
            let want = if row[0] == root {
                Value::Null
            } else {
                root.clone()
            };
            assert_eq!(row[1], want, "the immediate dominator of {:?}", row[0]);
        }
        lab.db.close().await.unwrap();
    });
}

lpg_test! {
    /// rmp #416: the dominators over a breadth-first order are petgraph's,
    /// on random graphs with cycles, self-loops, parallel edges and nodes
    /// out of reach.
    fn dominators_equal_petgraphs(ctx) {
        use petgraph::graph::{DiGraph, NodeIndex};
        let mut g = ctx.stream("graphs");
        let cases: Vec<(usize, Vec<(usize, usize)>)> = (0..12)
            .map(|_| {
                let n = g.random_range(2..=40);
                let m = g.random_range(n / 2..=3 * n);
                let edges = (0..m).map(|_| (g.random_range(0..n), g.random_range(0..n)));
                (n, edges.collect())
            })
            .collect();
        current(async {
            for (n, edges) in cases {
                let mut d = DiGraph::<(), ()>::new();
                for _ in 0..n {
                    d.add_node(());
                }
                for (a, b) in &edges {
                    d.add_edge(NodeIndex::new(*a), NodeIndex::new(*b), ());
                }
                let doms = petgraph::algo::dominators::simple_fast(&d, NodeIndex::new(0));
                let mut want: Vec<(usize, Option<usize>)> = (0..n)
                    .map(|v| (v, doms.immediate_dominator(NodeIndex::new(v))))
                    .filter(|(v, dom)| *v == 0 || dom.is_some())
                    .map(|(v, dom)| (v, dom.map(NodeIndex::index)))
                    .collect();
                want.sort_unstable();
                let lab = Lab::new(&vec![0.0; n], &edges).await;
                let uid = |v: &Value| match v {
                    Value::Int(id) => {
                        let found = lab.nodes.iter().find(|x| x.0 == id.cast_unsigned());
                        Some(found.expect("a node").1)
                    }
                    Value::Null => None,
                    other => panic!("not an identifier: {other:?}"),
                };
                let c = record(&[("sourceNode", lab.node(0))]);
                let got = lab.call("gds.dominatorsSimpleFast.stream", &c, Limits::default());
                let mut got: Vec<(usize, Option<usize>)> = got
                    .await
                    .expect("the dominators")
                    .iter()
                    .map(|r| (uid(&r[0]).expect("a node"), uid(&r[1])))
                    .collect();
                got.sort_unstable();
                assert_eq!(got, want, "{edges:?}");
                lab.db.close().await.unwrap();
            }
        });
    }
}

/// rmp #416: a cycle of cost 0 beside a shortest path gives no other path,
/// and the search ends; it went round the cycle, its stack growing, before.
#[test]
fn all_shortest_paths_pass_over_a_cycle_of_cost_zero() {
    current(async {
        let edges = [(0, 1), (1, 3), (3, 1), (1, 2)];
        let lab = Lab::weighing(&[0.0; 4], &edges, 0.0).await;
        let c = record(&[
            ("sourceNode", lab.node(0)),
            ("targetNode", lab.node(2)),
            ("relationshipWeightProperty", txt("weight")),
        ]);
        let proc = "gds.allShortestPathsBetweenNodes.stream";
        let got = lab.bounded(proc, &c, 8 << 20).await.expect("the path");
        assert_eq!(got.len(), 1);
        assert_eq!(length(&got[0][4]), 3, "0, 1, 2");
        lab.db.close().await.unwrap();
    });
}

/// rmp #416: Seidel's recursion on a path of 300 nodes is nine levels deep,
/// each keeping a matrix.
#[test]
fn the_matrices_of_seidel_stay_within_the_memory_limit() {
    const N: usize = 300;
    current(async {
        let lab = Lab::new(&[0.0; N], &chain(N)).await;
        let none = record(&[]);
        let got = lab.bounded("gds.seidel.stream", &none, 24 << 20);
        let got = got.await.expect("the distances");
        assert_eq!(got.len(), N * N);
        let far = got.iter().filter(|r| r[2] == Value::Float((N - 1) as f64));
        assert_eq!(far.count(), 2, "from each end to the other");
        lab.db.close().await.unwrap();
    });
}

/// rmp #416: the similarity functions reserve the copies they make of their
/// arguments, here 300 000 numbers each. The lists are not parameters of the
/// statement, which charges those itself.
#[test]
fn the_similarity_functions_reserve_their_copies() {
    current(async {
        let lab = Lab::new(&[0.0; 1], &[]).await;
        let numbers = Value::List((0..300_000).map(int).collect::<Vec<_>>().into());
        for function in ["cosine", "pearson", "euclidean", "jaccard", "overlap"] {
            let seen = Arc::new(AtomicU64::new(0));
            let args = vec![numbers.clone(), numbers.clone()];
            let text = lab.probe(&format!("gds.similarity.{function}"), args, &seen);
            for (limit, code) in [(4, Some("51N73")), (32, None)] {
                let limits = Limits {
                    memory: Some(limit << 20),
                    ..Limits::default()
                };
                let r = lab.execute((text.clone(), Parameters::new()), limits).await;
                let r = r.map(|rows| rows.len());
                let got = r.as_ref().err().map(Error::code);
                assert_eq!(got, code, "{function} under {limit} MiB");
            }
        }
        lab.db.close().await.unwrap();
    });
}

/// The edges of a graph over `n` nodes where a Dijkstra search from node 0
/// decreases the distance of every later node at each node it settles, so
/// that each edge gives a heap entry, most of them long out of date: `u` to
/// `v > u` costs `(v - u)^2`, and the shortest path goes through every node.
fn improving(n: usize) -> Vec<Edge> {
    (0..n)
        .flat_map(|u| (u + 1..n).map(move |v| (u, v, ((v - u) * (v - u)) as f64)))
        .collect()
}

/// rmp #416: the heap of every Dijkstra search holds O(N) entries on a graph
/// where a heap that keeps each node's old entries holds one per edge.
#[test]
fn the_heap_of_dijkstra_takes_no_memory_per_edge() {
    const LIMIT: u64 = 16 << 20;
    current(async {
        let weight = record(&[("relationshipWeightProperty", txt("weight"))]);
        // One search, on the statement's thread.
        const N: usize = 600;
        let lab = Lab::weighted(&[0.0; N], &improving(N)).await;
        let from = with(&weight, "sourceNode", lab.node(0));
        let pair = with(&from, "targetNode", lab.node(N - 1));
        for (proc, config, count) in [
            ("gds.shortestPath.dijkstra.stream", &pair, 1),
            ("gds.allShortestPaths.dijkstra.stream", &from, N),
            ("gds.allShortestPathsBetweenNodes.stream", &pair, 1),
            ("gds.shortestPath.yens.stream", &with(&pair, "k", int(1)), 1),
        ] {
            let got = lab.bounded(proc, config, LIMIT).await;
            let got = got.unwrap_or_else(|e| panic!("{proc}: {e}"));
            assert_eq!(got.len(), count, "{proc}");
            let far = got.iter().find(|r| length(&r[4]) == N);
            let far = far.unwrap_or_else(|| panic!("{proc}: the path over all nodes"));
            assert_eq!(far[3], Value::Float((N - 1) as f64), "{proc}");
        }
        lab.db.close().await.unwrap();

        // A search per source, on the workers.
        const M: usize = 300;
        let lab = Lab::weighted(&[0.0; M], &improving(M)).await;
        for proc in ["gds.johnson.stream", "gds.allShortestPaths.stream"] {
            for workers in [1, 4] {
                let c = with(&weight, "concurrency", int(workers));
                let got = lab.bounded(proc, &c, LIMIT).await;
                let got = got.unwrap_or_else(|e| panic!("{proc}: {e}"));
                // Every pair in edge direction, and each node with itself.
                assert_eq!(got.len(), M * (M + 1) / 2, "{proc}");
            }
        }
        lab.db.close().await.unwrap();
    });
}

/// rmp #416: the heap of weighted betweenness holds O(N) entries on the same
/// graph, where a heap that keeps each node's old entries holds one per edge.
#[test]
fn the_heap_of_weighted_betweenness_takes_no_memory_per_edge() {
    const N: usize = 300;
    current(async {
        let lab = Lab::weighted(&[0.0; N], &improving(N)).await;
        let weight = record(&[("relationshipWeightProperty", txt("weight"))]);
        for workers in [1, 4] {
            let c = with(&weight, "concurrency", int(workers));
            let got = lab.bounded("gds.betweenness.stream", &c, 16 << 20).await;
            // Every shortest path follows the chain: node `i` lies between
            // the `i` nodes before it and the `N - 1 - i` after it.
            for r in got.expect("the scores") {
                let i = lab.uid(&r[0]);
                assert_eq!(r[1], Value::Float((i * (N - 1 - i)) as f64), "node {i}");
            }
        }
        lab.db.close().await.unwrap();
    });
}

/// rmp #416: the row of a circuit of 5 000 nodes is reserved.
#[test]
fn the_row_of_a_long_circuit_stays_within_the_memory_limit() {
    const N: usize = 5_000;
    current(async {
        let edges: Vec<(usize, usize)> = (0..N).map(|i| (i, (i + 1) % N)).collect();
        let lab = Lab::new(&[0.0; N], &edges).await;
        let got = lab
            .bounded("gds.elementaryCircuits.stream", &record(&[]), 16 << 20)
            .await
            .expect("the circuit");
        assert_eq!(got.len(), 1);
        let longest = got[0].iter().filter_map(|v| match v {
            Value::List(l) => Some(l.len()),
            _ => None,
        });
        assert!(longest.max() >= Some(N), "{} columns", got[0].len());
        lab.db.close().await.unwrap();
    });
}

/// The edges of `hubs` nodes joined to each other and to `leaves` nodes.
fn hubs(hubs: usize, leaves: usize) -> Vec<(usize, usize)> {
    (0..hubs)
        .flat_map(|h| (h + 1..hubs + leaves).map(move |v| (h, v)))
        .collect()
}

/// rmp #416: clique counting on nodes of a large degree, whose candidate
/// lists hold all their neighbours at every level.
#[test]
fn the_candidates_of_clique_counting_stay_within_the_memory_limit() {
    const LEAVES: usize = 1_000;
    current(async {
        let lab = Lab::new(&[0.0; 4 + LEAVES], &hubs(4, LEAVES)).await;
        for workers in [1, 4] {
            let c = record(&[("concurrency", int(workers))]);
            let got = lab.bounded("gds.cliqueCounting.stream", &c, 16 << 20).await;
            let got = got.expect("the counts");
            assert_eq!(got.len(), 4 + LEAVES);
            for r in got {
                // Cliques of 3, 4 and 5 nodes with the node: the other hubs
                // chosen, with a leaf or without one.
                let l = LEAVES as i64;
                let want = if lab.uid(&r[0]) < 4 {
                    [3 + 3 * l, 1 + 3 * l, l]
                } else {
                    [6, 4, 1]
                };
                assert_eq!(r[1], Value::List(want.map(Value::Int).to_vec().into()));
            }
        }
        lab.db.close().await.unwrap();
    });
}

/// Runs the clique search from every node with its list allocated at the
/// bound that `nested_lists` computes: it never grows.
fn run_nested(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => {
        let s = kernels::simple(p, r.mem)?;
        let (widest, entries) = nested_lists(&s, r)?;
        assert_eq!(Some(widest), (0..s.len()).map(|v| s.of(v).len()).max());
        let mut lists = Vec::with_capacity(entries);
        let room = lists.capacity();
        for v in 0..s.len() {
            lists.clear();
            lists.extend(s.of(v));
            let from = lists.clone();
            let mut counts = Vec::new();
            assert!(extend_cliques(&s, &mut lists, 0, 0, &mut counts, &mut Pace::new(r.sched)));
            assert_eq!(lists, from, "the list is left as it was");
            assert_eq!(lists.capacity(), room, "node {v}: more than {entries} entries");
        }
        Ok(Output::Rows { rows: OutRows::new(), extra: Vec::new() })
    })
}

/// An entry that runs [`run_nested`].
static NESTED: Entry = Entry {
    stream: "t.nested",
    undirected: true,
    run: run_nested,
    ..Entry::BASE
};

lpg_test! {
    /// rmp #416: the nested candidate lists of a clique search never hold
    /// more entries than the bound reserved for them.
    fn nested_candidate_lists_stay_within_their_bound(ctx) {
        let mut g = ctx.stream("graphs");
        let mut cases = vec![(8, hubs(8, 0)), (30, hubs(4, 26))];
        for _ in 0..8 {
            let n = g.random_range(3..=14);
            let share = g.random_range(0.2..=1.0);
            let pairs = (0..n).flat_map(|a| (a + 1..n).map(move |b| (a, b)));
            cases.push((n, pairs.filter(|_| g.random::<f64>() < share).collect()));
        }
        current(async {
            for (n, edges) in cases {
                let lab = Lab::new(&vec![0.0; n], &edges).await;
                lab.register(&NESTED);
                let got = lab.call("t.nested", &record(&[]), Limits::default()).await;
                got.unwrap_or_else(|e| panic!("{edges:?}: {e}"));
                lab.db.close().await.unwrap();
            }
        });
    }
}

/// rmp #416: a breadth-first level with 180 000 candidates holds them once.
#[test]
fn the_candidates_of_a_breadth_first_level_stay_within_the_memory_limit() {
    const A: usize = 300;
    const B: usize = 600;
    current(async {
        // Node 0 to each node of A, and each of A to each of B.
        let mut edges: Vec<(usize, usize)> = (1..=A).map(|a| (0, a)).collect();
        edges.extend((1..=A).flat_map(|a| (1..=B).map(move |b| (a, A + b))));
        let lab = Lab::new(&[0.0; A + B + 1], &edges).await;
        let from = record(&[("sourceNode", lab.node(0))]);
        for workers in [1, 4] {
            let c = with(&from, "concurrency", int(workers));
            let got = lab.bounded("gds.bfs.stream", &c, 16 << 20).await;
            assert_eq!(length(&got.expect("the order")[0][1]), A + B + 1);
        }
        lab.db.close().await.unwrap();
    });
}

/// rmp #416: 20 000 topological levels of one node each: their headers and
/// allocations are reserved.
#[test]
fn many_topological_levels_stay_within_the_memory_limit() {
    const N: usize = 20_000;
    current(async {
        let lab = Lab::new(&vec![0.0; N], &chain(N)).await;
        let proc = "gds.dag.topologicalSort.stream";
        let c = record(&[
            ("computeMaxDistanceFromSource", Value::Bool(true)),
            ("concurrency", int(1)),
        ]);
        let got = lab.bounded(proc, &c, 16 << 20).await.expect("the order");
        assert_eq!(got.len(), N);
        for (i, row) in got.iter().enumerate() {
            assert_eq!(row[1], Value::Float(i as f64));
        }
        lab.db.close().await.unwrap();
    });
}

/// The predecessor cycles of [`many_negative_cycles_stay_within_the_memory_limit`].
const CYCLES: usize = 8_000;

/// Collects the negative cycles of a tree where the predecessor of each node
/// is the source of its one incoming edge: Bellman-Ford comes to that tree
/// after as many rounds as there are nodes, which is too slow for a test.
fn cycles<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let n = p.node_count();
    r.mem
        .grow(kernels::tree_bytes(n) + n * size_of::<usize>())?;
    let mut t = Tree::new(n);
    let mut changing = Vec::with_capacity(n);
    for v in 0..n {
        let (u, slot) = p.inc(v).next().expect("an incoming edge");
        (t.dist[v], t.pred[v], t.slot[v]) = (0.0, u.index(), slot);
        if v < u.index() {
            changing.push(v);
        }
    }
    let found = negative_cycles(p, r, true, &t, &changing)?;
    assert_eq!(found.len(), CYCLES);
    for ((nodes, slots), v) in found.iter().zip(&changing) {
        assert_eq!((nodes[0], nodes[2]), (*v, *v), "the smallest node first");
        assert_eq!((nodes.len(), slots.len()), (3, 2));
    }
    Ok(Output::Rows {
        rows: OutRows::new(),
        extra: Vec::new(),
    })
}

fn run_cycles(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => cycles(p, r))
}

/// rmp #416: 8 000 negative cycles, kept until the rows are written.
#[test]
fn many_negative_cycles_stay_within_the_memory_limit() {
    static ENTRY: Entry = Entry {
        stream: "t.cycles",
        run: run_cycles,
        ..WEIGHTED
    };
    current(async {
        // Pairs of nodes joined both ways.
        let edges: Vec<(usize, usize)> = (0..CYCLES)
            .flat_map(|i| [(2 * i, 2 * i + 1), (2 * i + 1, 2 * i)])
            .collect();
        let lab = Lab::new(&vec![0.0; 2 * CYCLES], &edges).await;
        lab.register(&ENTRY);
        let c = record(&[("relationshipWeightProperty", txt("weight"))]);
        let got = lab.bounded("t.cycles", &c, 16 << 20).await;
        assert!(got.expect("the run").is_empty());
        lab.db.close().await.unwrap();
    });
}

/// rmp #416: delta-stepping where 1 000 nodes of the second bucket are
/// listed again in each of the 200 phases of the first.
#[test]
fn the_buckets_of_delta_stepping_stay_within_the_memory_limit() {
    const PHASES: usize = 200;
    const LEAVES: usize = 1_000;
    current(async {
        // A path of weight 1 per edge from node 0; from its node `i` to
        // `hub` a cost that makes the distance of `hub` 500 - i, one less at
        // each phase; and from `hub` to each leaf.
        let hub = PHASES + 1;
        let mut edges: Vec<Edge> = (0..PHASES).map(|i| (i, i + 1, 1.0)).collect();
        edges.extend((0..=PHASES).map(|i| (i, hub, (500 - 2 * i) as f64)));
        edges.extend((1..=LEAVES).map(|l| (hub, hub + l, 700.0)));
        let lab = Lab::weighted(&vec![0.0; hub + LEAVES + 1], &edges).await;
        let c = record(&[
            ("sourceNode", lab.node(0)),
            ("relationshipWeightProperty", txt("weight")),
            ("delta", Value::Float(1_000.0)),
        ]);
        let proc = "gds.allShortestPaths.delta.stream";
        let got = lab.bounded(proc, &c, 16 << 20).await.expect("the paths");
        assert_eq!(got.len(), hub + LEAVES + 1);
        // 300 to `hub` over the whole path, and 700 more.
        let far = got.iter().filter(|r| r[3] == Value::Float(1_000.0));
        assert_eq!(far.count(), LEAVES);
        lab.db.close().await.unwrap();
    });
}

/// rmp #416: node similarity whose filters list 100 000 nodes.
#[test]
fn the_filters_of_node_similarity_stay_within_the_memory_limit() {
    const LISTED: usize = 100_000;
    current(async {
        let lab = Lab::new(&[0.0; 4], &[(0, 3), (1, 3), (2, 3)]).await;
        let list = |uid: usize| Value::List(vec![lab.node(uid); LISTED].into());
        let c = record(&[("sourceNodeFilter", list(0)), ("targetNodeFilter", list(1))]);
        let proc = "gds.nodeSimilarity.filtered.stream";
        let got = lab.bounded(proc, &c, 24 << 20).await.expect("the pairs");
        assert_eq!(got.len(), 1, "the pair of nodes 0 and 1");
        lab.db.close().await.unwrap();
    });
}

/// Dijkstra's search as lpg ran it before the heap was bounded (rmp #416):
/// every entry stays in the heap until it is popped. `visited` marks the
/// nodes left out, and `cost` gives the cost of an edge from its ends, its
/// position and its weight.
fn old_dijkstra<I: Ix>(
    p: &DiskProjection<I>,
    source: usize,
    weighted: bool,
    stop: Option<usize>,
    mut visited: Vec<bool>,
    cost: impl Fn(usize, usize, usize, f64) -> f64,
) -> Tree {
    let mut t = Tree::new(p.node_count());
    let mut heap = BinaryHeap::new();
    t.dist[source] = 0.0;
    heap.push(MinScored(0.0, source));
    while let Some(MinScored(d, u)) = heap.pop() {
        if visited[u] {
            continue;
        }
        if stop == Some(u) {
            break;
        }
        visited[u] = true;
        for (x, slot, c) in p.out_w(u, weighted) {
            let x = x.index();
            if visited[x] {
                continue;
            }
            let next = d + cost(u, x, slot, c);
            if next < t.dist[x] {
                t.dist[x] = next;
                t.pred[x] = u;
                t.slot[x] = slot;
                heap.push(MinScored(next, x));
            }
        }
    }
    t
}

/// The dependencies of source `s` over the weighted projection, as lpg
/// computed them before rmp #416: a heap that keeps every entry.
fn old_brandes<I: Ix>(p: &DiskProjection<I>, s: usize, acc: &mut [f64]) {
    let n = p.node_count();
    let (mut sigma, mut delta) = (vec![0.0f64; n], vec![0.0f64; n]);
    let mut dist = vec![f64::INFINITY; n];
    let mut settled = vec![false; n];
    let mut pos = vec![0usize; n];
    let mut stack = Vec::new();
    let mut heap = BinaryHeap::new();
    sigma[s] = 1.0;
    dist[s] = 0.0;
    heap.push(MinScored(0.0, s));
    while let Some(MinScored(d, u)) = heap.pop() {
        if settled[u] || d > dist[u] {
            continue;
        }
        settled[u] = true;
        pos[u] = stack.len();
        stack.push(u);
        for (w, _, c) in p.out_w(u, true) {
            let w = w.index();
            if settled[w] {
                continue;
            }
            let next = d + c;
            if next < dist[w] {
                dist[w] = next;
                sigma[w] = sigma[u];
                heap.push(MinScored(next, w));
            } else if next == dist[w] {
                sigma[w] += sigma[u];
            }
        }
    }
    for (i, &w) in stack.iter().enumerate().rev() {
        let coeff = (1.0 + delta[w]) / sigma[w];
        for (v, _, c) in p.inc_w(w, true) {
            let v = v.index();
            if settled[v] && pos[v] < i && dist[v] + c == dist[w] {
                delta[v] += sigma[v] * coeff;
            }
        }
        if w != s {
            acc[w] += delta[w];
        }
    }
}

/// The breadth-first order as lpg computed it before rmp #416: every
/// candidate of a level sorted, and each node's first one kept.
fn old_bfs(
    targets: &super::derived::Derived,
    n: usize,
    source: usize,
    max_depth: Option<u64>,
    targets_of: &[usize],
) -> Vec<usize> {
    let mut visited = vec![false; n];
    let mut order = vec![source];
    visited[source] = true;
    let (mut start, mut depth) = (0, 0);
    while max_depth != Some(depth) {
        let level = &order[start..];
        if let Some(pos) = level.iter().position(|v| targets_of.contains(v)) {
            order.truncate(start + pos + 1);
            break;
        }
        let mut cand: Vec<(usize, usize, usize)> = Vec::new();
        for (pos, v) in level.iter().enumerate() {
            let ranked = targets.of(*v).iter().enumerate();
            cand.extend(ranked.map(|(rank, w)| (pos, rank, w)));
        }
        cand.sort_unstable();
        start = order.len();
        for (_, _, w) in cand {
            if !visited[w] {
                visited[w] = true;
                order.push(w);
            }
        }
        if order.len() == start {
            break;
        }
        depth += 1;
    }
    order
}

/// Kahn's levels, one node at a time.
fn old_levels<I: Ix>(p: &DiskProjection<I>) -> Vec<Vec<usize>> {
    let n = p.node_count();
    let mut indeg: Vec<usize> = (0..n).map(|v| p.inc(v).count()).collect();
    let mut level: Vec<usize> = (0..n).filter(|v| indeg[*v] == 0).collect();
    let mut out = Vec::new();
    while !level.is_empty() {
        let mut next = Vec::new();
        for v in &level {
            for (w, _) in p.out(*v) {
                indeg[w.index()] -= 1;
                if indeg[w.index()] == 0 {
                    next.push(w.index());
                }
            }
        }
        next.sort_unstable();
        out.push(std::mem::replace(&mut level, next));
    }
    out
}

/// A tree with its distances as bits.
fn bits(t: &Tree) -> (Vec<u64>, &[usize], &[usize]) {
    let dist = t.dist.iter().map(|d| d.to_bits()).collect();
    (dist, &t.pred, &t.slot)
}

/// Compares the kernels with their old forms from every node.
fn compare<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let n = p.node_count();
    let plain = |_: usize, _: usize, _: usize, c: f64| c;
    let targets = super::derived::targets(p, r.mem)?;
    assert_eq!(kernels::levels(p, r.sched, r.mem)?, old_levels(p));
    // Potentials that leave every cost at least 0: distances, cut off at 5.
    let h = old_dijkstra(p, 0, true, None, vec![false; n], plain).dist;
    let h: Vec<f64> = h.iter().map(|d| d.min(5.0)).collect();
    // The state of one source is reused for the next, as in a block.
    let mut brandes = Brandes::new(n, true);
    let (mut new, mut old) = (vec![0.0; n], vec![0.0; n]);
    let mut pace = Pace::new(r.sched);
    for s in 0..n {
        assert!(brandes.add(p, s, true, 1.0, &mut new, &mut pace));
        old_brandes(p, s, &mut old);
        let bits = |xs: &[f64]| xs.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
        assert_eq!(bits(&new), bits(&old), "the dependencies, up to source {s}");
    }
    for s in 0..n {
        let t = (s * 7 + 3) % n;
        for (w, stop) in [(true, None), (true, Some(t)), (false, None)] {
            let old = old_dijkstra(p, s, w, stop, vec![false; n], plain);
            let new = kernels::dijkstra(p, s, w, stop);
            assert_eq!(bits(&new), bits(&old), "from {s}, {w}, to {stop:?}");
        }

        let out: Vec<bool> = (0..n).map(|v| v != s && (v + s) % 5 == 0).collect();
        let cut: BTreeSet<usize> = (0..p.edge_count()).filter(|e| (e + s) % 4 == 0).collect();
        let uncut = |_: usize, _: usize, slot: usize, c: f64| {
            if cut.contains(&slot) {
                f64::INFINITY
            } else {
                c
            }
        };
        let old = old_dijkstra(p, s, true, Some(t), out.clone(), uncut);
        let new = filtered_dijkstra(p, true, s, t, &out, &cut);
        assert_eq!(bits(&new), bits(&old), "filtered, from {s} to {t}");

        let shifted = |u: usize, x: usize, _: usize, c: f64| c + h[u] - h[x];
        let mut old = old_dijkstra(p, s, true, None, vec![false; n], shifted).dist;
        for (x, d) in old.iter_mut().enumerate() {
            if d.is_finite() {
                *d = *d + h[x] - h[s];
            }
        }
        assert_eq!(reweighted_dijkstra(p, s, &h, true), old, "reweighted, {s}");

        // Each call sorts the adjacency again: from three nodes only.
        if s >= 3 {
            continue;
        }
        for (depth, ends) in [(None, &[][..]), (Some(2), &[]), (None, &[t])] {
            let new = kernels::bfs(p, r.sched, r.mem, s, depth, ends)?;
            let old = old_bfs(&targets, n, s, depth, ends);
            assert_eq!(new, old, "breadth-first, from {s}, {depth:?}, {ends:?}");
        }
    }
    Ok(Output::Rows {
        rows: OutRows::new(),
        extra: Vec::new(),
    })
}

fn run_compare(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => compare(p, r))
}

/// An entry that runs [`compare`].
static COMPARE: Entry = Entry {
    stream: "t.compare",
    run: run_compare,
    ..WEIGHTED
};

lpg_test! {
    /// rmp #416: Dijkstra with a bounded heap, plain, filtered and
    /// reweighted, Brandes's weighted dependencies, the breadth-first order and the topological levels are
    /// those of the forms they replace, predecessors and edges included: on
    /// random graphs with ties, costs of 0, cycles, self-loops and parallel
    /// edges, and on graphs that fill the heap many times.
    fn the_kernels_equal_their_old_forms(ctx) {
        let mut g = ctx.stream("graphs");
        let cases: Vec<(usize, Vec<Edge>)> = (0..12)
            .map(|k| {
                if k % 3 == 0 {
                    // The nodes of `improving` in random order.
                    let n = g.random_range(20..=40);
                    let mut at: Vec<usize> = (0..n).collect();
                    for i in 1..n {
                        at.swap(i, g.random_range(0..=i));
                    }
                    let edges = improving(n).into_iter();
                    (n, edges.map(|(a, b, c)| (at[a], at[b], c)).collect())
                } else {
                    let n = g.random_range(2..=30);
                    // Without cycles in half of them.
                    let dag = k % 3 == 1;
                    let edges = (0..g.random_range(n..=6 * n)).map(|_| {
                        let (a, b) = (g.random_range(0..n), g.random_range(0..n));
                        let c = f64::from(g.random_range(0..=4_u8));
                        if dag { (a.min(b), a.max(b), c) } else { (a, b, c) }
                    });
                    // One edge at least: without any, no element ever had
                    // the property `weight`, and the call is refused.
                    let first = dag.then_some((0, 1, 1.0));
                    let kept = edges.filter(|e| !dag || e.0 != e.1);
                    (n, first.into_iter().chain(kept).collect())
                }
            })
            .collect();
        current(async {
            for (n, edges) in cases {
                let lab = Lab::weighted(&vec![0.0; n], &edges).await;
                lab.register(&COMPARE);
                for orientation in ["NATURAL", "REVERSE", "UNDIRECTED"] {
                    let c = record(&[
                        ("relationshipWeightProperty", txt("weight")),
                        ("orientation", txt(orientation)),
                    ]);
                    let got = lab.call("t.compare", &c, Limits::default()).await;
                    let got = got.unwrap_or_else(|e| panic!("{orientation}: {edges:?}: {e}"));
                    assert!(got.is_empty());
                }
                lab.db.close().await.unwrap();
            }
        });
    }
}

/// rmp #417: a run ends with 25N14 within 1 s of `cancel`, of
/// `terminate_transaction` and of a time limit, and the session accepts a new
/// statement: Floyd-Warshall over 1 500 nodes, several seconds of one kernel
/// on the statement's thread, and a random walk of `walksPerNode` without
/// bound, a loop on the workers that only a stop ends.
#[test]
fn a_running_kernel_stops_within_a_second() {
    const N: usize = 1_500;
    const RUNS_FOR: Duration = Duration::from_millis(500);
    current(async {
        let edges: Vec<(usize, usize)> = (1..N).map(|i| (i - 1, i)).collect();
        let lab = Lab::new(&[0.0; N], &edges).await;
        let other = lab.db.session(OWNER, None, None).await.unwrap();
        let endless = record(&[("walkLength", int(100)), ("walksPerNode", int(i64::MAX))]);
        for (proc, config) in [
            ("gds.floydWarshall.stream", record(&[])),
            ("gds.randomWalk.stream", endless),
        ] {
            for how in ["cancel", "terminate_transaction", "a time limit"] {
                let limits = Limits {
                    time: (how == "a time limit").then_some(RUNS_FOR),
                    ..Limits::default()
                };
                let (session, other) = (lab.s.clone(), other.clone());
                let stop = tokio::spawn(async move {
                    tokio::time::sleep(RUNS_FOR).await;
                    let at = Instant::now();
                    match how {
                        "cancel" => assert!(session.cancel(), "a statement runs"),
                        "terminate_transaction" => {
                            let listed = other.list_transactions().await.unwrap();
                            assert_eq!(listed.len(), 1, "one transaction runs");
                            assert!(other.terminate_transaction(listed[0].id).await.unwrap());
                        }
                        _ => {}
                    }
                    at
                });
                let r = lab.call(proc, &config, limits).await;
                let ended = Instant::now();
                let at = stop.await.unwrap();
                let r = r.map(|rows| rows.len());
                assert_eq!(r.expect_err(how).code(), "25N14", "{proc}: {how}");
                let took = ended.saturating_duration_since(at);
                eprintln!("{proc}: {how}: ended after {took:?}");
                assert!(took < STOPPED_WITHIN, "{proc}: {how}: ended after {took:?}");
                rows(&lab.s, "RETURN 1 AS x", Parameters::new())
                    .await
                    .unwrap_or_else(|e| panic!("{proc}: after {how}: {e}"));
            }
        }
        lab.db.close().await.unwrap();
    });
}
