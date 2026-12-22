//! Tests of the memory and the status checks of the similarity, path,
//! random-walk and link-prediction entries (rmp #416, #417, #418): what
//! K-nearest neighbours and Yen's paths hold stays within the transaction's
//! memory limit whatever `topK` and `k` are, `randomJoins` of any size gives
//! the lists its draws give, and every loop whose length depends on the data
//! or on a setting checks the statement's status.
//!
//! Every run under test also checks its heap against its own reservations
//! ([`super::mem_check`]), so memory a run does not charge fails it.

use std::time::{Duration, Instant};

use rand::RngExt;

use super::AlgoMode;
use super::mem_check::RECORD;
use super::tests_paths::{call_text, int, txt};
use crate::proc::{Body, ReadContext, ReadProcedure, Rows, Signature};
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

/// A database with nodes `(:V {uid: i, x: xs[i]})` and `edges`, all of type
/// `E` and weight -1.
struct Lab {
    _dir: tempfile::TempDir,
    db: Database,
    s: Session,
    /// The nodes in dense-index order: element identifier, `uid` and `x`.
    nodes: Vec<(u64, usize, f64)>,
    /// The procedures registered by [`Lab::checks`].
    probes: AtomicU64,
}

impl Lab {
    async fn new(xs: &[f64], edges: &[(usize, usize)]) -> Lab {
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
                .map(|(src, dst)| GenEdge {
                    src: *src,
                    dst: *dst,
                    ty: "E".to_owned(),
                    props: vec![("weight".to_owned(), Value::Float(-1.0))],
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

    /// The outcome of `proc` in a transaction with `limits`.
    async fn call(
        &self,
        proc: &str,
        config: &Value,
        limits: Limits,
    ) -> Result<Vec<Vec<Value>>, Error> {
        let options = TransactionOptions {
            limits: Some(limits),
            ..TransactionOptions::default()
        };
        let tx = self.s.begin(options).await.expect("a transaction");
        let (text, ps) = call_text(proc, &[], config);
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
        *RECORD.lock().expect("the record") = Some(Vec::new());
        let limits = Limits {
            memory: Some(limit),
            time: Some(Duration::from_secs(60)),
            ..Limits::default()
        };
        let r = self.call(proc, config, limits).await;
        let runs = RECORD.lock().expect("the record").take();
        let heap = runs.iter().flatten().map(|f| f.heap).max();
        let heap = heap.expect("the run's figures");
        eprintln!("{proc}: peak heap {heap} B under a limit of {limit} B");
        assert!(heap <= limit + ALLOWANCE, "{proc}: peak heap {heap} B");
        r
    }

    /// The status checks that one run of `proc` with `args` makes.
    async fn checks(&self, proc: &str, args: Vec<Value>) -> u64 {
        let seen = Arc::new(AtomicU64::new(0));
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
        rows(&self.s, &format!("CALL {name}()"), Parameters::new())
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

/// rmp #417: Floyd-Warshall over 1 500 nodes, several seconds of one kernel,
/// ends with 25N14 within 1 s of `cancel`, of `terminate_transaction` and of
/// a time limit, and the session accepts a new statement.
#[test]
fn a_running_kernel_stops_within_a_second() {
    const N: usize = 1_500;
    const RUNS_FOR: Duration = Duration::from_millis(500);
    current(async {
        let edges: Vec<(usize, usize)> = (1..N).map(|i| (i - 1, i)).collect();
        let lab = Lab::new(&[0.0; N], &edges).await;
        let other = lab.db.session(OWNER, None, None).await.unwrap();
        let proc = "gds.floydWarshall.stream";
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
            let r = lab.call(proc, &record(&[]), limits).await;
            let ended = Instant::now();
            let at = stop.await.unwrap();
            let r = r.map(|rows| rows.len());
            assert_eq!(r.expect_err(how).code(), "25N14", "{how}");
            let took = ended.saturating_duration_since(at);
            eprintln!("{how}: ended after {took:?}");
            assert!(took < STOPPED_WITHIN, "{how}: ended after {took:?}");
            rows(&lab.s, "RETURN 1 AS x", Parameters::new())
                .await
                .unwrap_or_else(|e| panic!("after {how}: {e}"));
        }
        lab.db.close().await.unwrap();
    });
}
