//! Tests of the status checks in the long loops of the graph algorithms
//! (rmp #417). A call of each family runs far longer than the test waits;
//! its time limit, `cancel` and `terminate_transaction` must end it with
//! 25N14 within [`SLACK`], and its temporary files must be gone. The
//! kernels copied from petgraph and nalgebra to carry a check must give the
//! original's result, bit for bit. Graph data lives under
//! `/tmp/lpgram` (CLAUDE.md).

use std::cell::Cell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use petgraph::visit::EdgeRef;
use petgraph::{Directed, EdgeType, Graph, Undirected};
use rand::{RngExt, SeedableRng};

use super::sched::{PACE, Pace};
use super::structure::sort_paced;
use super::tests_paths::{call_text, int, txt};
use crate::test_support::algo::{AllowAll, record, rows};
use crate::test_support::generator::{GenEdge, GenNode, OracleGraph, load_oracle, write_oracle};
use crate::test_support::{OWNER, TestContext, WAIT_BOUND, graph_dir, lpg_test, no_flush};
use crate::types::Value;
use crate::{Database, Limits, Options, Parameters, Session};

/// The memory cap of these databases.
const CAP: u64 = 256 << 20;

/// How long a call runs before it is stopped: past its projection.
const LIMIT: Duration = Duration::from_millis(1_500);

/// How long after its stop a call may return.
const SLACK: Duration = Duration::from_millis(1_000);

fn current<F: std::future::Future<Output = ()>>(f: F) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a runtime")
        .block_on(f);
}

/// The nodes and edges of a test graph; a node's `uid` is its position.
#[derive(Default)]
struct Plan {
    nodes: Vec<GenNode>,
    edges: Vec<GenEdge>,
}

impl Plan {
    /// Adds a node labelled `label` with the properties `props`.
    fn node(&mut self, label: &str, props: &[(&str, f64)]) -> usize {
        let uid = self.nodes.len();
        let mut all = vec![("uid".to_owned(), Value::Int(uid as i64))];
        all.extend(
            props
                .iter()
                .map(|(k, x)| ((*k).to_owned(), Value::Float(*x))),
        );
        self.nodes.push(GenNode {
            labels: vec![label.to_owned()],
            props: all,
        });
        uid
    }

    /// Adds an edge of type `ty` with the properties `props`.
    fn edge(&mut self, src: usize, dst: usize, ty: &str, props: &[(&str, f64)]) {
        self.edges.push(GenEdge {
            directed: true,
            src,
            dst,
            ty: ty.to_owned(),
            props: props
                .iter()
                .map(|(k, x)| ((*k).to_owned(), Value::Float(*x)))
                .collect(),
        });
    }

    /// `n` nodes `V` and the edges `edges` of type `E`.
    fn of(n: usize, edges: impl IntoIterator<Item = (usize, usize)>) -> Plan {
        let mut g = Plan::default();
        for _ in 0..n {
            g.node("V", &[]);
        }
        for (a, b) in edges {
            g.edge(a, b, "E", &[]);
        }
        g
    }

    async fn load(self) -> Lab {
        let dir = graph_dir();
        let db = Database::create(
            dir.path(),
            no_flush(),
            CAP,
            OWNER,
            Options::new(std::sync::Arc::new(AllowAll)),
        )
        .await
        .expect("create");
        let s = db.session(OWNER, None, None).await.expect("session");
        let files = tempfile::tempdir().expect("a directory for the CSV files");
        write_oracle(
            files.path(),
            &OracleGraph {
                nodes: self.nodes,
                edges: self.edges,
                directed: true,
            },
        );
        load_oracle(&s, files.path()).await;
        Lab { dir, db, s }
    }
}

/// The files under `dir`, in every folder, in order. A file or a folder
/// may be removed while they are read.
fn files_under(dir: &Path) -> BTreeSet<PathBuf> {
    let mut out = BTreeSet::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(files_under(&p));
        } else {
            out.insert(p);
        }
    }
    out
}

/// A database holding a [`Plan`].
struct Lab {
    dir: tempfile::TempDir,
    db: Database,
    s: Session,
}

impl Lab {
    /// Every node, by `uid`.
    async fn nodes(&self) -> Vec<Value> {
        rows(
            &self.s,
            "MATCH (n:V) RETURN n, n.uid AS u ORDER BY u",
            Parameters::new(),
        )
        .await
        .unwrap()
        .into_iter()
        .map(|mut r| r.remove(0))
        .collect()
    }

    /// Calls `proc` over the nodes `V` and the edges `E` on one worker, and
    /// stops it in each way after [`LIMIT`] (module documentation). With
    /// `spills`, the call must hold temporary files when it is stopped.
    async fn stops(&self, proc: &str, args: &[Value], keys: &[(&str, Value)], spills: bool) {
        let mut config = vec![
            ("nodeLabels", txt("V")),
            ("relationshipTypes", txt("E")),
            ("concurrency", int(1)),
        ];
        config.extend(keys.iter().cloned());
        let (text, ps) = call_text(proc, args, &record(&config));
        let tmp = self.dir.path().join("tmp");
        let kept = files_under(&tmp);
        for how in ["timed out", "cancelled", "terminated"] {
            let s = self.db.session(OWNER, None, None).await.unwrap();
            if how == "timed out" {
                s.set_limits(Limits {
                    time: Some(LIMIT),
                    ..Limits::default()
                });
            }
            let mut due = Instant::now() + LIMIT;
            let (runner, text, ps) = (s.clone(), text.clone(), ps.clone());
            let run = tokio::spawn(async move {
                let r = rows(&runner, &text, ps).await.map(|r| r.len());
                (r, Instant::now())
            });
            if how == "timed out" {
                // Still well inside the run.
                tokio::time::sleep(LIMIT / 2).await;
            } else {
                tokio::time::sleep(LIMIT).await;
            }
            let held = files_under(&tmp);
            if how != "timed out" {
                let ids = self.s.list_transactions().await.unwrap();
                assert_eq!(ids.len(), 1, "{proc} still runs");
                due = Instant::now();
                if how == "cancelled" {
                    assert!(s.cancel(), "{proc}: a running statement is cancelled");
                } else {
                    assert!(self.s.terminate_transaction(ids[0].id).await.unwrap());
                }
            }
            let (r, at) = tokio::time::timeout(WAIT_BOUND, run)
                .await
                .unwrap_or_else(|_| panic!("{proc} {how} never ended"))
                .unwrap();
            let e = r.expect_err(proc);
            assert_eq!(e.code(), "25N14", "{proc} {how}: {e}");
            assert!(e.message().contains(how), "{proc}: {}", e.message());
            let late = at.saturating_duration_since(due);
            assert!(late <= SLACK, "{proc} {how}: {late:?} late");
            if spills {
                assert_ne!(held, kept, "{proc} {how}: no temporary file while it ran");
            }
            assert_eq!(files_under(&tmp), kept, "{proc} {how}: its temporary files");
        }
    }

    async fn close(self) {
        self.db.close().await.unwrap();
    }
}

/// `m` edges between `n` nodes, drawn from `seed`.
fn uniform(seed: u64, n: usize, m: usize) -> Vec<(usize, usize)> {
    let mut r = rand::rngs::ChaCha8Rng::seed_from_u64(seed);
    (0..m)
        .map(|_| (r.random_range(0..n), r.random_range(0..n)))
        .collect()
}

/// `structure.rs`, ALG-190: a complete graph of 24 nodes holds no induced
/// complete graph of 12 nodes beside a node apart, which the search learns
/// only at its last node: it tries each of the 24!/12! injections of the
/// others first.
#[test]
fn subgraph_isomorphism_stops() {
    current(async {
        let mut g = Plan::default();
        for (label, ty, n) in [("V", "E", 24), ("P", "F", 12)] {
            let first = g.nodes.len();
            for _ in 0..n {
                g.node(label, &[]);
            }
            for a in first..first + n {
                for b in (first..first + n).filter(|b| *b != a) {
                    g.edge(a, b, ty, &[]);
                }
            }
        }
        g.node("P", &[]);
        let l = g.load().await;
        l.stops(
            "gds.isIsomorphicSubgraph.stream",
            &[],
            &[
                ("otherNodeLabels", txt("P")),
                ("otherRelationshipTypes", txt("F")),
            ],
            false,
        )
        .await;
        l.close().await;
    });
}

/// `centrality.rs`: the searches of ALG-039 (betweenness), and the
/// simulations of ALG-059 (CELF), whose number the configuration sets.
#[test]
fn centralities_stop() {
    current(async {
        let l = Plan::of(20_000, uniform(39, 20_000, 60_000)).load().await;
        l.stops("gds.betweenness.stream", &[], &[], false).await;
        l.stops(
            "gds.influenceMaximization.celf.stream",
            &[],
            &[
                ("seedSetSize", int(10)),
                ("monteCarloSimulations", int(1_000_000_000)),
            ],
            false,
        )
        .await;
        l.close().await;
    });
}

/// `measures.rs`: Bellman-Ford on a path against the order of its nodes,
/// one pass over the nodes per node (ALG-120 with weights).
#[test]
fn weighted_eccentricity_stops() {
    current(async {
        const N: usize = 20_000;
        let mut g = Plan::of(N, []);
        for v in 1..N {
            g.edge(v, v - 1, "E", &[("weight", 1.0)]);
        }
        // From node 0 to the far end: every node reaches every other.
        g.edge(0, N - 1, "E", &[("weight", 1.0)]);
        let l = g.load().await;
        l.stops(
            "gds.eccentricity.stream",
            &[],
            &[("relationshipWeightProperty", txt("weight"))],
            false,
        )
        .await;
        l.close().await;
    });
}

/// `matching.rs`: maximum matching between 8 000 nodes and 24 000: each of
/// the 16 000 nodes that stay single searches all that its alternating
/// paths reach. Its simple graph is a derived one, in temporary files,
/// which go with the stopped call.
#[test]
fn a_maximum_matching_stops_and_removes_its_files() {
    current(async {
        let (a, b) = (8_000, 24_000);
        let edges = uniform(177, a, 3 * b)
            .into_iter()
            .enumerate()
            .map(|(i, (x, _))| (x, a + i / 3));
        let l = Plan::of(a + b, edges).load().await;
        l.stops("gds.maximumMatching.stream", &[], &[], true).await;
        l.close().await;
    });
}

/// `cycles.rs`: Christofides' tour of 2 000 points, whose odd nodes a
/// minimum-weight perfect matching pairs in cubic time (ALG-187).
#[test]
fn a_christofides_tour_stops() {
    current(async {
        let mut r = rand::rngs::ChaCha8Rng::seed_from_u64(187);
        let mut g = Plan::default();
        for _ in 0..2_000 {
            let (lat, lng) = (r.random_range(-60.0..60.0), r.random_range(-170.0..170.0));
            g.node("V", &[("lat", lat), ("lng", lng)]);
        }
        g.edge(0, 1, "E", &[]);
        let l = g.load().await;
        let points = Value::List(l.nodes().await.into());
        l.stops("tsp.solve", &[points, txt("1.5_approx")], &[], false)
            .await;
        l.close().await;
    });
}

/// `trees.rs`: the determinants of a matrix of 1 500 rows, one per prime
/// (ALG-151).
#[test]
fn a_count_of_spanning_trees_stops() {
    current(async {
        const N: usize = 1_500;
        let edges = (1..N).map(|v| (v - 1, v)).chain(uniform(151, N, 6_000));
        let l = Plan::of(N, edges).load().await;
        let undirected = [("orientation", txt("UNDIRECTED"))];
        l.stops("gds.countSpanningTrees.stream", &[], &undirected, false)
            .await;
        l.close().await;
    });
}

/// `community.rs`: the restarts of ALG-078, whose number the configuration
/// sets.
#[test]
fn a_max_k_cut_stops() {
    current(async {
        let l = Plan::of(5_000, uniform(78, 5_000, 20_000)).load().await;
        l.stops(
            "gds.maxkcut.stream",
            &[],
            &[("k", int(3)), ("iterations", int(1_000_000_000))],
            false,
        )
        .await;
        l.close().await;
    });
}

/// `components.rs`: the peeling of a path, two nodes per round (ALG-093).
#[test]
fn a_k_core_decomposition_stops() {
    current(async {
        const N: usize = 60_000;
        let l = Plan::of(N, (1..N).map(|v| (v - 1, v))).load().await;
        l.stops("gds.kcore.stream", &[], &[], false).await;
        l.close().await;
    });
}

/// `flow.rs`: the potentials of ALG-157 on a path against the order of its
/// arcs, one pass over the arcs per node.
#[test]
fn a_minimum_cost_flow_stops() {
    current(async {
        const N: usize = 20_000;
        let mut g = Plan::of(N, []);
        for v in 1..N {
            g.edge(v, v - 1, "E", &[("capacity", 1.0), ("cost", -1.0)]);
        }
        for (a, b) in uniform(157, N, 40_000) {
            if a != b {
                let (from, to) = (a.max(b), a.min(b));
                g.edge(from, to, "E", &[("capacity", 1.0), ("cost", 1.0)]);
            }
        }
        let l = g.load().await;
        let nodes = l.nodes().await;
        l.stops(
            "gds.maxFlow.minCost.stream",
            &[],
            &[
                ("sourceNodes", nodes[N - 1].clone()),
                ("targetNodes", nodes[0].clone()),
                ("capacityProperty", txt("capacity")),
                ("costProperty", txt("cost")),
            ],
            false,
        )
        .await;
        l.close().await;
    });
}

/// A check that never stops the work.
const FREE: &dyn Fn() -> bool = &|| true;

/// A pace checks once per [`PACE`] units, however they are split, and
/// stays stopped once the check has said so.
#[test]
fn a_pace_checks_once_per_amount_of_work() {
    for step in [1, 7, PACE - 1, PACE, 3 * PACE] {
        let asked = Cell::new(0usize);
        let check = || {
            asked.set(asked.get() + 1);
            asked.get() < 3
        };
        let mut pace = Pace::new(&check as &dyn Fn() -> bool);
        let mut went = 0usize;
        while pace.go(step) {
            went += 1;
        }
        assert_eq!(asked.get(), 3, "step {step}");
        // A check comes with the step that completes an amount of work.
        let units = (went + 1) * step;
        assert!(units >= 3 * PACE, "step {step}: {units}");
        assert!(units < 3 * (PACE + step), "step {step}: {units}");
        assert!(!pace.go(0) && !pace.go(1), "step {step}: it stays stopped");
        assert_eq!(asked.get(), 3, "step {step}: and asks no more");
    }
}

lpg_test! {
    /// [`sort_paced`] gives the order of the stable `slice::sort_by`.
    fn a_paced_sort_is_the_stable_sort(ctx) {
        for _ in 0..ctx.at_least(20) {
            let n = ctx.next_in(0..30_000usize);
            let keys = ctx.next_in(1..2_000u32);
            let mut v: Vec<(u32, usize)> =
                (0..n).map(|i| (ctx.rng().random_range(0..keys), i)).collect();
            let mut want = v.clone();
            want.sort_by_key(|x| std::cmp::Reverse(x.0));
            assert!(sort_paced(&mut v, &mut Pace::new(FREE), |a, b| b.0.cmp(&a.0)));
            assert_eq!(v, want);
        }
    }
}

/// A graph of up to `max` nodes and random edges, with weights 1 and 2.
fn random_graph<Ty: EdgeType>(ctx: &mut TestContext, max: usize) -> Graph<(), u32, Ty> {
    let n = ctx.next_in(0..=max);
    let mut g = Graph::with_capacity(n, 0);
    let nodes: Vec<_> = (0..n).map(|_| g.add_node(())).collect();
    let percent = ctx.next_in(0..=100u32);
    for i in 0..n {
        // As the kernel's callers build it: one edge per pair at most.
        for j in (if g.is_directed() { 0 } else { i })..n {
            if ctx.rng().random_range(0..100u32) < percent {
                g.add_edge(nodes[i], nodes[j], ctx.rng().random_range(1..=2));
            }
        }
    }
    g
}

/// `g` with its nodes in another order.
fn shuffled<Ty: EdgeType>(ctx: &mut TestContext, g: &Graph<(), u32, Ty>) -> Graph<(), u32, Ty> {
    let n = g.node_count();
    let mut to: Vec<usize> = (0..n).collect();
    for i in 1..n {
        to.swap(i, ctx.next_in(0..=i));
    }
    let mut out = Graph::with_capacity(n, g.edge_count());
    let nodes: Vec<_> = (0..n).map(|_| out.add_node(())).collect();
    for e in g.edge_references() {
        out.add_edge(
            nodes[to[e.source().index()]],
            nodes[to[e.target().index()]],
            *e.weight(),
        );
    }
    out
}

fn isomorphisms_agree<Ty: EdgeType>(ctx: &mut TestContext) {
    use petgraph::algo::{is_isomorphic_matching, is_isomorphic_subgraph_matching};
    let a = random_graph::<Ty>(ctx, 6);
    let b = if ctx.next_in(0..2u32) == 0 {
        shuffled(ctx, &a)
    } else {
        random_graph::<Ty>(ctx, 7)
    };
    let nodes = |_: &(), _: &()| true;
    let edges = |x: &u32, y: &u32| x == y;
    let got = |subgraph| super::structure::is_isomorphic(&a, &b, subgraph, &mut Pace::new(FREE));
    assert_eq!(
        got(false),
        is_isomorphic_matching(&a, &b, nodes, edges),
        "{a:?} {b:?}"
    );
    assert_eq!(
        got(true),
        is_isomorphic_subgraph_matching(&a, &b, nodes, edges),
        "a subgraph: {a:?} {b:?}"
    );
}

lpg_test! {
    /// The VF2 of `structure.rs` answers as petgraph's, directed and not.
    fn isomorphism_answers_as_petgraph(ctx) {
        for _ in 0..ctx.at_least(400) {
            isomorphisms_agree::<Directed>(ctx);
            isomorphisms_agree::<Undirected>(ctx);
        }
    }
}

lpg_test! {
    /// `matching::mates` pairs the nodes petgraph's functions pair.
    fn matchings_are_petgraphs(ctx) {
        for _ in 0..ctx.at_least(300) {
            let n = ctx.next_in(1..40usize);
            let m = ctx.next_in(0..3 * n);
            let mut g = petgraph::graph::UnGraph::<(), ()>::default();
            let nodes: Vec<_> = (0..n).map(|_| g.add_node(())).collect();
            for _ in 0..m {
                let (a, b) = (ctx.next_in(0..n), ctx.next_in(0..n));
                if a != b && g.find_edge(nodes[a], nodes[b]).is_none() {
                    g.add_edge(nodes[a], nodes[b], ());
                }
            }
            for greedy in [true, false] {
                let want = if greedy {
                    petgraph::algo::greedy_matching(&g)
                } else {
                    petgraph::algo::maximum_matching(&g)
                };
                let want: Vec<usize> = nodes
                    .iter()
                    .map(|v| want.mate(*v).map_or(n, |m| m.index()))
                    .collect();
                let got = super::matching::mates(&g, greedy, &mut Pace::new(FREE));
                assert_eq!(&got[..n], &want[..], "greedy {greedy}: {g:?}");
            }
        }
    }
}

lpg_test! {
    /// `matching::feedback_sequence` gives petgraph's feedback arc set.
    fn feedback_arc_sets_are_petgraphs(ctx) {
        for _ in 0..ctx.at_least(300) {
            let n = ctx.next_in(1..40usize);
            let edges: Vec<(usize, usize)> = (0..ctx.next_in(0..4 * n))
                .map(|_| (ctx.rng().random_range(0..n), ctx.rng().random_range(0..n)))
                .collect();
            let mut g = petgraph::graph::DiGraph::<(), ()>::default();
            let nodes: Vec<_> = (0..n).map(|_| g.add_node(())).collect();
            for (a, b) in &edges {
                g.add_edge(nodes[*a], nodes[*b], ());
            }
            let want: BTreeSet<usize> = petgraph::algo::greedy_feedback_arc_set(&g)
                .map(|e| e.id().index())
                .collect();
            let seq = super::matching::feedback_sequence(n, &edges, &mut Pace::new(FREE));
            let got: BTreeSet<usize> = (0..edges.len())
                .filter(|e| seq[edges[*e].0] >= seq[edges[*e].1])
                .collect();
            assert_eq!(got, want, "{n} {edges:?}");
        }
    }
}

lpg_test! {
    /// `trees::f64_det` gives the bits of nalgebra's determinant, singular
    /// matrices and rows of zeros included.
    fn determinants_have_nalgebras_bits(ctx) {
        for _ in 0..ctx.at_least(400) {
            let k = ctx.next_in(0..14usize);
            let most = ctx.next_in(1..=1_000_000i64);
            let zeros = ctx.next_in(0..=90u32);
            let mut a: Vec<i64> = (0..k * k)
                .map(|_| {
                    if ctx.rng().random_range(0..100u32) < zeros {
                        0
                    } else {
                        ctx.rng().random_range(-most..=most)
                    }
                })
                .collect();
            if k > 1 && ctx.next_in(0..4u32) == 0 {
                // Two equal rows.
                a.copy_within(0..k, (k - 1) * k);
            }
            let want = nalgebra::DMatrix::from_fn(k, k, |i, j| a[i * k + j] as f64).determinant();
            let got = super::trees::f64_det(&a, k, FREE);
            assert_eq!(got.to_bits(), want.to_bits(), "{k} {a:?}: {got} {want}");
        }
    }
}
