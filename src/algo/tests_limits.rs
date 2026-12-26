//! Tests of the time limit in the algorithms that ran past it (rmp #223):
//! ALG-173 `independent_set` and `saturation_largest_first`, ALG-078's
//! Fiduccia-Mattheyses passes and ALG-157's Bellman-Ford potentials. Each
//! call starts in a transaction whose time limit expires in the step under
//! test, the limit set from a measured run of the same graph, and must
//! fail with 25N14 within a bound that one step of the old check spacing
//! exceeds. Also the reservation of ALG-030 against its input (rmp
//! #224), ALG-157 on inputs where rounding made a reduced cost negative
//! (rmp #230), and the two ALG-173 strategies against their quadratic
//! form (rmp #231). Graph data lives under `/tmp/lpgram` (CLAUDE.md).

use std::time::{Duration, Instant};

use super::tests_paths::{call_text, int, txt};
use crate::test_support::algo::{AllowAll, drain, record};
use crate::test_support::generator::{GenEdge, GenNode, OracleGraph, load_oracle, write_oracle};
use crate::test_support::{OWNER, graph_dir, no_flush};
use crate::types::Value;
use crate::{Database, Limits, Options, Parameters, Session, TransactionOptions};

/// The memory cap of these databases.
const CAP: u64 = 256 << 20;

/// How far past the limit a stopped call may return.
const SLACK: Duration = Duration::from_millis(1500);

fn current<F: std::future::Future<Output = ()>>(f: F) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a runtime")
        .block_on(f);
}

/// A database holding `g`.
async fn loaded(g: &OracleGraph) -> (tempfile::TempDir, Database, Session) {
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
    write_oracle(files.path(), g);
    load_oracle(&s, files.path()).await;
    (dir, db, s)
}

/// An edge: its ends and its numeric properties.
type Edge = (usize, usize, Vec<(&'static str, f64)>);

/// `n` nodes `V` and the edges `(src, dst, props)` of type `E`.
fn graph(n: usize, edges: Vec<Edge>) -> OracleGraph {
    OracleGraph {
        nodes: (0..n)
            .map(|i| GenNode {
                labels: vec!["V".to_owned()],
                props: vec![("uid".to_owned(), Value::Int(i as i64))],
            })
            .collect(),
        edges: edges
            .into_iter()
            .map(|(src, dst, props)| GenEdge {
                directed: true,
                src,
                dst,
                ty: "E".to_owned(),
                props: props
                    .into_iter()
                    .map(|(k, x)| (k.to_owned(), Value::Float(x)))
                    .collect(),
            })
            .collect(),
        directed: true,
    }
}

/// Runs `text` with `ps` in a transaction limited to `limit` (or none);
/// returns its outcome and how long it took.
async fn timed(
    s: &Session,
    text: &str,
    ps: &Parameters,
    limit: Option<Duration>,
) -> (Result<Vec<Vec<Value>>, crate::Error>, Duration) {
    let tx = s
        .begin(TransactionOptions {
            limits: Some(Limits {
                time: limit,
                ..Limits::default()
            }),
            ..TransactionOptions::default()
        })
        .await
        .unwrap();
    let t0 = Instant::now();
    let r = match tx.execute(text, ps.clone()).await {
        Ok(st) => drain(st).await,
        Err(e) => Err(e),
    };
    let took = t0.elapsed();
    // A stopped transaction may refuse the rollback; the session is free
    // again either way.
    let _ = tx.rollback().await;
    (r, took)
}

/// Asserts that `r` is 25N14 within [`SLACK`] of `limit`.
fn stopped(what: &str, r: Result<Vec<Vec<Value>>, crate::Error>, took: Duration, limit: Duration) {
    match r {
        Ok(rows) => panic!(
            "{what}: ran to the end ({} rows) in {took:?} past a {limit:?} limit",
            rows.len()
        ),
        Err(e) => assert_eq!(e.code(), "25N14", "{what}: {e}"),
    }
    eprintln!("rmp #223: {what} stopped after {took:?} (limit {limit:?})");
    assert!(
        took < limit + SLACK,
        "{what}: stopped {:?} after its {limit:?} limit",
        took.saturating_sub(limit)
    );
}

/// A seeded uniform random edge list: `m` edges between `n` nodes.
fn uniform(seed: u64, n: usize, m: usize) -> Vec<(usize, usize)> {
    use rand::{RngExt, SeedableRng};
    let mut r = rand::rngs::ChaCha8Rng::seed_from_u64(seed);
    (0..m)
        .map(|_| (r.random_range(0..n), r.random_range(0..n)))
        .collect()
}

/// rmp #223 AC 2, ALG-173: `independent_set` and
/// `saturation_largest_first` on 40 000 nodes stop with 25N14 at a limit
/// a quarter of their own unlimited call on the same graph; before rmp
/// #223, neither strategy reached a status check. Since rmp #231 both are
/// O((n + m) log n) per pass, so the limit is taken from each strategy's
/// own call instead of three times the `largest_first` call.
#[test]
fn greedy_colouring_strategies_stop_at_the_time_limit() {
    current(async {
        let edges = uniform(173, 40_000, 80_000)
            .into_iter()
            .map(|(a, b)| (a, b, Vec::new()))
            .collect();
        let (_d, db, s) = loaded(&graph(40_000, edges)).await;
        let config = record(&[
            ("nodeLabels", txt("V")),
            ("relationshipTypes", txt("E")),
            ("concurrency", int(1)),
        ]);
        let call = |strategy: &str| {
            call_text(
                "graph_coloring.color_graph",
                &[record(&[("strategy", txt(strategy))])],
                &config,
            )
        };
        for strategy in ["independent_set", "saturation_largest_first"] {
            let (text, ps) = call(strategy);
            let (r, base) = timed(&s, &text, &ps, None).await;
            assert_eq!(r.unwrap().len(), 40_000);
            let limit = base / 4;
            let (r, took) = timed(&s, &text, &ps, Some(limit)).await;
            stopped(strategy, r, took, limit);
        }
        db.close().await.unwrap();
    });
}

/// rmp #223 AC 2, ALG-157: minimum-cost flow over a path of 20 000 nodes
/// whose edges point down with cost −1, beside 40 000 more downward edges
/// of cost 1, so the Bellman-Ford potentials need a pass per node (each
/// pass relaxes the path one edge further) over 120 000 arcs; the limit,
/// twice the call with positive costs plus 300 ms, expires in those
/// passes, and the call stops with 25N14 within the slack; before, the
/// passes had no status check.
#[test]
fn min_cost_flow_potentials_stop_at_the_time_limit() {
    current(async {
        const N: usize = 20_000;
        let mut edges: Vec<Edge> = (1..N)
            .map(|i| {
                (
                    i,
                    i - 1,
                    vec![("capacity", 1.0), ("cost", -1.0), ("weight", 1.0)],
                )
            })
            .collect();
        for (a, b) in uniform(157, N, 40_000) {
            if a != b {
                let (hi, lo) = (a.max(b), a.min(b));
                edges.push((
                    hi,
                    lo,
                    vec![("capacity", 1.0), ("cost", 1.0), ("weight", 1.0)],
                ));
            }
        }
        let (_d, db, s) = loaded(&graph(N, edges)).await;
        let node = |uid: usize| {
            let s = &s;
            async move {
                let r = crate::test_support::algo::rows(
                    s,
                    &format!("MATCH (n:V {{uid: {uid}}}) RETURN n"),
                    Parameters::new(),
                )
                .await
                .unwrap();
                r[0][0].clone()
            }
        };
        let (source, target) = (node(N - 1).await, node(0).await);
        let call = |cost: &str| {
            call_text(
                "gds.maxFlow.minCost.stream",
                &[],
                &record(&[
                    ("nodeLabels", txt("V")),
                    ("relationshipTypes", txt("E")),
                    ("sourceNodes", source.clone()),
                    ("targetNodes", target.clone()),
                    ("capacityProperty", txt("capacity")),
                    ("costProperty", txt(cost)),
                    ("concurrency", int(1)),
                ]),
            )
        };
        let (text, ps) = call("weight");
        let (r, base) = timed(&s, &text, &ps, None).await;
        r.unwrap();
        let limit = 2 * base + Duration::from_millis(300);
        let (text, ps) = call("cost");
        let (r, took) = timed(&s, &text, &ps, Some(limit)).await;
        stopped("min-cost flow", r, took, limit);
        db.close().await.unwrap();
    });
}

/// rmp #230, ALG-157: four graphs found by a replica of the old loop
/// (scratch search, weights of six decimals) where rounding makes a
/// reduced cost about −1e-17 and the old Dijkstra relaxed a settled node,
/// so `via` held a cycle and the path walk never reached the source
/// (before: 25N14 at the limit). The flow and cost must equal NetworkX
/// 3.7's `max_flow_min_cost` on the same arcs with the weights scaled to
/// integers (exact), from node 0 to the node of greatest uid, both
/// directions of each edge with capacity and cost its weight.
#[test]
fn min_cost_flow_terminates_where_rounding_made_a_reduced_cost_negative() {
    type Case = (usize, &'static [(usize, usize, f64)], f64, f64);
    const CASES: [Case; 4] = [
        (
            5,
            &[
                (0, 2, 0.012674),
                (3, 1, 0.010292),
                (0, 3, 0.043844),
                (2, 1, 0.059524),
                (0, 4, 0.001911),
                (4, 1, 0.076606),
                (3, 4, 0.024075),
                (3, 2, 0.092724),
                (0, 1, 0.063306),
            ],
            0.102592,
            0.012289270014,
        ),
        (
            6,
            &[
                (2, 5, 0.088643),
                (4, 0, 0.066287),
                (0, 3, 0.063616),
                (2, 4, 0.001104),
                (1, 0, 0.032055),
                (5, 3, 0.090715),
                (3, 4, 0.045859),
            ],
            0.091819,
            0.015487512671,
        ),
        (
            5,
            &[
                (4, 2, 0.094878),
                (2, 1, 0.049064),
                (3, 2, 0.085281),
                (0, 1, 0.011843),
                (1, 4, 0.072686),
                (0, 2, 0.069499),
                (3, 1, 0.021699),
                (0, 3, 0.019421),
                (3, 4, 0.015435),
            ],
            0.100763,
            0.013416747146,
        ),
        (
            6,
            &[
                (3, 0, 0.051955),
                (4, 2, 0.027098),
                (2, 5, 0.021177),
                (0, 5, 0.034804),
                (0, 1, 0.042144),
                (0, 4, 0.027799),
                (4, 1, 0.027055),
                (3, 5, 0.068028),
                (5, 1, 0.060261),
            ],
            0.156702,
            0.014134102129,
        ),
    ];
    current(async {
        for (i, (n, edges, want_flow, want_cost)) in CASES.iter().enumerate() {
            let g = graph(
                *n,
                edges
                    .iter()
                    .map(|(a, b, w)| (*a, *b, vec![("weight", *w)]))
                    .collect(),
            );
            let (_d, db, s) = loaded(&g).await;
            let nodes = crate::test_support::algo::rows(
                &s,
                "MATCH (n:V) RETURN n, n.uid",
                Parameters::new(),
            )
            .await
            .unwrap();
            // The stream's rows hold node identifiers (`id_value`).
            let uid = |v: &Value| {
                let id = match v {
                    Value::Int(i) => Value::Node(i.cast_unsigned()),
                    other => other.clone(),
                };
                match nodes.iter().find(|r| r[0] == id).map(|r| &r[1]) {
                    Some(Value::Int(u)) => *u as usize,
                    _ => panic!("a node of the graph"),
                }
            };
            let node =
                |u: usize| nodes.iter().find(|r| r[1] == Value::Int(u as i64)).unwrap()[0].clone();
            let (text, ps) = call_text(
                "gds.maxFlow.minCost.stream",
                &[],
                &record(&[
                    ("nodeLabels", txt("V")),
                    ("relationshipTypes", txt("E")),
                    ("orientation", txt("UNDIRECTED")),
                    ("sourceNodes", node(0)),
                    ("targetNodes", node(n - 1)),
                    ("capacityProperty", txt("weight")),
                    ("costProperty", txt("weight")),
                    ("concurrency", int(1)),
                ]),
            );
            let (r, took) = timed(&s, &text, &ps, Some(Duration::from_secs(20))).await;
            let rows = r.unwrap_or_else(|e| panic!("case {i}: {e} after {took:?}"));
            let weight = |a: usize, b: usize| {
                edges
                    .iter()
                    .find(|(x, y, _)| (*x, *y) == (a, b) || (*x, *y) == (b, a))
                    .map(|e| e.2)
                    .unwrap()
            };
            let (mut flow, mut cost) = (0.0, 0.0);
            for row in &rows {
                let (a, b) = (uid(&row[0]), uid(&row[1]));
                let Value::Float(f) = row[2] else {
                    panic!("a flow")
                };
                cost += f * weight(a, b);
                if b == n - 1 {
                    flow += f;
                }
                if a == n - 1 {
                    flow -= f;
                }
            }
            eprintln!(
                "rmp #230 case {i}: flow {flow} (NetworkX {want_flow}), cost {cost} (NetworkX {want_cost})"
            );
            assert!(
                (flow - want_flow).abs() <= 1e-12,
                "case {i}: flow {flow} against {want_flow}"
            );
            assert!(
                (cost - want_cost).abs() <= 1e-12,
                "case {i}: cost {cost} against {want_cost}"
            );
            db.close().await.unwrap();
        }
    });
}

/// rmp #234, ALG-157 (capacity scaling): on seeded random digraphs with
/// integer and with six-decimal capacities and costs, one or two sources
/// and targets, antiparallel edges, the stream's flow is a maximum flow
/// of minimum cost: within the capacities (the super arcs' too), conserved
/// at every other node, no path from the super source to the super sink
/// in the residual graph, and no negative-cost cycle in it (Bellman-Ford
/// with a 1e-9 tolerance). The three conditions together prove both
/// optimalities, whatever the decomposition into rows.
#[test]
fn min_cost_flow_is_a_maximum_flow_without_negative_residual_cycles() {
    use rand::{RngExt, SeedableRng};
    const EPS: f64 = 1e-9;
    current(async {
        let mut positive = 0;
        for seed in 0..12u64 {
            let mut g = rand::rngs::ChaCha8Rng::seed_from_u64(seed);
            let n = 8 + 4 * (seed as usize % 6);
            let fractional = seed % 2 == 1;
            let value = |g: &mut rand::rngs::ChaCha8Rng, hi: u32| -> f64 {
                if fractional {
                    f64::from(g.random_range(0..hi * 1_000_000)) / 1e6
                } else {
                    f64::from(g.random_range(0..hi))
                }
            };
            let mut pairs = std::collections::BTreeSet::new();
            while pairs.len() < 3 * n {
                let (a, b) = (g.random_range(0..n), g.random_range(0..n));
                if a != b {
                    pairs.insert((a, b));
                }
            }
            let edges: Vec<(usize, usize, f64, f64)> = pairs
                .into_iter()
                .map(|(a, b)| (a, b, value(&mut g, 10), value(&mut g, 5)))
                .collect();
            let k = 1 + seed as usize % 2;
            let sources: Vec<usize> = (0..k).collect();
            let targets: Vec<usize> = (n - k..n).collect();
            let og = graph(
                n,
                edges
                    .iter()
                    .map(|(a, b, c, w)| (*a, *b, vec![("capacity", *c), ("cost", *w)]))
                    .collect(),
            );
            let (_d, db, s) = loaded(&og).await;
            let nodes = crate::test_support::algo::rows(
                &s,
                "MATCH (n:V) RETURN n, n.uid",
                Parameters::new(),
            )
            .await
            .unwrap();
            let uid = |v: &Value| {
                let id = match v {
                    Value::Int(i) => Value::Node(i.cast_unsigned()),
                    other => other.clone(),
                };
                match nodes.iter().find(|r| r[0] == id).map(|r| &r[1]) {
                    Some(Value::Int(u)) => *u as usize,
                    _ => panic!("a node of the graph"),
                }
            };
            let node =
                |u: usize| nodes.iter().find(|r| r[1] == Value::Int(u as i64)).unwrap()[0].clone();
            let list = |xs: &[usize]| Value::List(xs.iter().map(|x| node(*x)).collect());
            let (text, ps) = call_text(
                "gds.maxFlow.minCost.stream",
                &[],
                &record(&[
                    ("nodeLabels", txt("V")),
                    ("relationshipTypes", txt("E")),
                    ("sourceNodes", list(&sources)),
                    ("targetNodes", list(&targets)),
                    ("capacityProperty", txt("capacity")),
                    ("costProperty", txt("cost")),
                    ("concurrency", int(1)),
                ]),
            );
            let (r, _) = timed(&s, &text, &ps, Some(Duration::from_secs(60))).await;
            let rows = r.unwrap_or_else(|e| panic!("seed {seed}: {e}"));
            // The flow of each edge (no parallel edges).
            let mut flow = std::collections::BTreeMap::new();
            for row in &rows {
                let Value::Float(f) = row[2] else {
                    panic!("a flow")
                };
                *flow.entry((uid(&row[0]), uid(&row[1]))).or_insert(0.0) += f;
            }
            // The residual graph: nodes 0..n, super source n, sink n + 1.
            let (ss, tt) = (n, n + 1);
            let mut arcs: Vec<(usize, usize, f64, f64)> = Vec::new();
            let mut bal = vec![0.0f64; n];
            let (mut out_cap, mut in_cap) = (vec![0.0f64; n], vec![0.0f64; n]);
            for (a, b, c, w) in &edges {
                let f = flow.remove(&(*a, *b)).unwrap_or(0.0);
                assert!(
                    f >= -EPS && f <= c + EPS,
                    "seed {seed}: flow {f} on ({a}, {b}) of capacity {c}"
                );
                bal[*a] += f;
                bal[*b] -= f;
                out_cap[*a] += c;
                in_cap[*b] += c;
                arcs.push((*a, *b, c - f, *w));
                arcs.push((*b, *a, f, -*w));
            }
            assert!(flow.is_empty(), "seed {seed}: rows off the edges {flow:?}");
            for v in 0..n {
                if sources.contains(&v) {
                    assert!(
                        bal[v] >= -EPS && bal[v] <= out_cap[v] + EPS,
                        "seed {seed}: source {v}"
                    );
                    arcs.push((ss, v, out_cap[v] - bal[v], 0.0));
                    arcs.push((v, ss, bal[v], 0.0));
                } else if targets.contains(&v) {
                    assert!(
                        bal[v] <= EPS && -bal[v] <= in_cap[v] + EPS,
                        "seed {seed}: target {v}"
                    );
                    arcs.push((v, tt, in_cap[v] + bal[v], 0.0));
                    arcs.push((tt, v, -bal[v], 0.0));
                } else {
                    assert!(
                        bal[v].abs() <= EPS,
                        "seed {seed}: {v} not conserved: {}",
                        bal[v]
                    );
                }
            }
            let total: f64 = sources.iter().map(|x| bal[*x]).sum();
            if total > EPS {
                positive += 1;
            }
            // Maximum: the sink is not reachable in the residual graph.
            let mut seen = vec![false; n + 2];
            let mut stack = vec![ss];
            seen[ss] = true;
            while let Some(u) = stack.pop() {
                for (x, y, r, _) in &arcs {
                    if *x == u && *r > EPS && !seen[*y] {
                        seen[*y] = true;
                        stack.push(*y);
                    }
                }
            }
            assert!(
                !seen[tt],
                "seed {seed}: an augmenting path remains (flow {total})"
            );
            // Minimum cost: no negative-cost cycle among the residual arcs.
            let mut pot = vec![0.0f64; n + 2];
            let mut changed = true;
            for _ in 0..=n + 2 {
                changed = false;
                for (x, y, r, w) in &arcs {
                    if *r > EPS && pot[*x] + w < pot[*y] - EPS {
                        pot[*y] = pot[*x] + w;
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
            assert!(
                !changed,
                "seed {seed}: a negative-cost residual cycle (flow {total})"
            );
            eprintln!(
                "rmp #234 seed {seed}: n {n}, {} edges, flow {total}, {} rows",
                edges.len(),
                rows.len()
            );
            db.close().await.unwrap();
        }
        assert!(positive >= 8, "only {positive} graphs carried flow");
    });
}

/// The node order of NetworkX's `strategy_independent_set` and
/// `strategy_saturation_largest_first` as lpg computed them before rmp
/// #231 (quadratic scans, the smaller index on ties), over sorted
/// adjacency lists: the reference the new orders must equal.
fn naive_order(adj: &[Vec<usize>], strategy: &str) -> Vec<usize> {
    use std::collections::BTreeSet;
    let n = adj.len();
    let mut out = Vec::with_capacity(n);
    if strategy == "independent_set" {
        let mut remaining: BTreeSet<usize> = (0..n).collect();
        while !remaining.is_empty() {
            let mut left = remaining.clone();
            let mut set = Vec::new();
            while !left.is_empty() {
                let v = *left
                    .iter()
                    .min_by_key(|v| (adj[**v].iter().filter(|w| left.contains(w)).count(), **v))
                    .unwrap();
                set.push(v);
                left.remove(&v);
                for w in &adj[v] {
                    left.remove(w);
                }
            }
            set.sort_unstable();
            for v in &set {
                remaining.remove(v);
            }
            out.extend(set);
        }
    } else {
        let mut colors = vec![usize::MAX; n];
        let mut distinct: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
        for _ in 0..n {
            let mut best: Option<usize> = None;
            for v in 0..n {
                if colors[v] != usize::MAX {
                    continue;
                }
                let key = (distinct[v].len(), adj[v].len());
                if best.is_none_or(|b| key > (distinct[b].len(), adj[b].len())) {
                    best = Some(v);
                }
            }
            let v = best.unwrap();
            let mut c = 0;
            while adj[v].iter().any(|w| colors[*w] == c) {
                c += 1;
            }
            colors[v] = c;
            out.push(v);
            for w in &adj[v] {
                distinct[*w].insert(c);
            }
        }
    }
    out
}

/// rmp #231, ALG-173: on seeded random graphs (uniform, and with hubs:
/// half the edges at one of 10 nodes; self-loops and parallel edges
/// included, which the simple graph drops), `independent_set` and
/// `saturation_largest_first` give a proper colouring equal, node by
/// node, to the greedy colouring in the order of their quadratic form
/// before rmp #231 ([`naive_order`]).
#[test]
fn greedy_colouring_strategies_equal_their_quadratic_form() {
    use std::sync::atomic::Ordering::Relaxed;
    current(async {
        for (seed, n, m, hubs) in [
            (1u64, 300, 1_500, false),
            (2, 500, 4_000, true),
            (3, 64, 300, false),
        ] {
            let mut pairs = uniform(seed, n, m);
            if hubs {
                for (i, p) in pairs.iter_mut().enumerate() {
                    if i % 2 == 0 {
                        p.0 %= 10;
                    }
                }
            }
            let edges = pairs.iter().map(|(a, b)| (*a, *b, Vec::new())).collect();
            let (_d, db, s) = loaded(&graph(n, edges)).await;
            let nodes = crate::test_support::algo::rows(
                &s,
                "MATCH (n:V) RETURN n, n.uid",
                Parameters::new(),
            )
            .await
            .unwrap();
            // The projection indexes nodes by ascending identifier, and
            // both strategies break ties by index: the reference works on
            // those indexes (`rank`), not on `uid`.
            let mut ids: Vec<(u64, usize)> = nodes
                .iter()
                .map(|r| match (&r[0], &r[1]) {
                    (Value::Node(id), Value::Int(u)) => (*id, *u as usize),
                    _ => panic!("a node and its uid"),
                })
                .collect();
            ids.sort_unstable();
            let mut rank = vec![0; n];
            for (i, (_, u)) in ids.iter().enumerate() {
                rank[*u] = i;
            }
            let index = |v: &Value| match v {
                Value::Node(id) => ids.binary_search_by_key(id, |x| x.0).expect("a node"),
                other => panic!("not a node: {other:?}"),
            };
            let mut adj = vec![std::collections::BTreeSet::new(); n];
            for (a, b) in &pairs {
                if a != b {
                    adj[rank[*a]].insert(rank[*b]);
                    adj[rank[*b]].insert(rank[*a]);
                }
            }
            let adj: Vec<Vec<usize>> = adj.into_iter().map(|s| s.into_iter().collect()).collect();
            for strategy in ["independent_set", "saturation_largest_first"] {
                let order = naive_order(&adj, strategy);
                let mut want = vec![usize::MAX; n];
                for v in &order {
                    let mut c = 0;
                    while adj[*v].iter().any(|w| want[*w] == c) {
                        c += 1;
                    }
                    want[*v] = c;
                }
                let (text, ps) = call_text(
                    "graph_coloring.color_graph",
                    &[record(&[("strategy", txt(strategy))])],
                    &record(&[
                        ("nodeLabels", txt("V")),
                        ("relationshipTypes", txt("E")),
                        ("concurrency", int(1)),
                    ]),
                );
                // rmp #235: `independent_set` reads its rows in memory,
                // and again from the simple graph as when the reservation
                // is refused; both colourings must equal the reference.
                let mut rounds = vec![false];
                if strategy == "independent_set" {
                    rounds.push(true);
                }
                for disk in rounds {
                    super::matching::DISK_ROWS.store(disk, Relaxed);
                    super::matching::ROWS_IN_MEMORY.store(0, Relaxed);
                    let (r, _) = timed(&s, &text, &ps, None).await;
                    super::matching::DISK_ROWS.store(false, Relaxed);
                    if strategy == "independent_set" {
                        assert_eq!(
                            super::matching::ROWS_IN_MEMORY.load(Relaxed),
                            if disk { 1 } else { 2 },
                            "seed {seed}: rows in memory"
                        );
                    }
                    let mut got = vec![usize::MAX; n];
                    for row in r.unwrap() {
                        let Value::Int(c) = row[1] else {
                            panic!("a colour")
                        };
                        got[index(&row[0])] = c as usize;
                    }
                    for (v, ns) in adj.iter().enumerate() {
                        for w in ns {
                            assert_ne!(
                                got[v], got[*w],
                                "seed {seed} {strategy}: {v} and {w} share a colour"
                            );
                        }
                    }
                    assert_eq!(
                        got, want,
                        "seed {seed} {strategy} (disk rows {disk}): colours differ from the quadratic form"
                    );
                }
            }
            db.close().await.unwrap();
        }
    });
}

/// A read-only procedure that builds the undirected weighted projection
/// and its `Net`, requests a stop, and runs one Fiduccia-Mattheyses pass:
/// whether the pass failed with 25N14.
struct CutProbe {
    stopped: std::sync::Mutex<Option<bool>>,
}

impl crate::proc::ReadProcedure for CutProbe {
    fn call(
        &self,
        cx: &mut crate::proc::ReadContext<'_>,
        _: &[Value],
    ) -> Result<crate::proc::Rows, crate::Error> {
        use super::projection::{self, Any, Orientation, Spec};
        let g = cx.st.graphs[cx.graph];
        let mut mem = super::mem::Mem::new(cx.tx, cx.st);
        let spec = Spec {
            edge_props: vec!["weight".into()],
            ..Spec::default()
        };
        let Any::Small(p) = projection::build(&mut mem, &g, &spec, Orientation::Undirected, 1)?
        else {
            panic!("a small projection");
        };
        let net = super::community::Net::of(&p, &mut mem, true, None)?;
        let mut part: Vec<usize> = (0..net.len()).map(|v| v % 2).collect();
        // The statement is stopped: its next check fails.
        mem.st.check = Some(std::sync::Arc::new(|_| {
            Err(crate::Error::new(
                crate::gqlstatus::codes::C25N14,
                "transaction termination client error: the transaction was timed out",
            ))
        }));
        let r = super::community::refine_cut(&net, &mem, &mut part, 2, 0);
        mem.st.check = None;
        *self.stopped.lock().unwrap() = Some(matches!(&r, Err(e) if e.code() == "25N14"));
        Ok(Box::new(std::iter::empty()))
    }
}

/// rmp #223 AC 2, ALG-078: a Fiduccia-Mattheyses pass checks the
/// statement's status inside the pass, so a stop requested before it
/// fails the pass with 25N14 instead of letting it run to its end (before,
/// the only check was between two passes, 104-226 s apart on the kgs dev
/// prefix).
#[test]
fn a_max_k_cut_refinement_pass_checks_the_status() {
    current(async {
        let edges = uniform(780, 500, 5_000)
            .into_iter()
            .map(|(a, b)| (a, b, vec![("weight", 1.0)]))
            .collect();
        let (_d, db, s) = loaded(&graph(500, edges)).await;
        let probe = std::sync::Arc::new(CutProbe {
            stopped: std::sync::Mutex::new(None),
        });
        db.register_procedure(
            crate::proc::Signature::new("algo_cut_probe", vec![], &[]),
            probe.clone(),
        )
        .unwrap();
        crate::test_support::algo::rows(&s, "CALL algo_cut_probe()", Parameters::new())
            .await
            .unwrap();
        assert_eq!(*probe.stopped.lock().unwrap(), Some(true));
        db.close().await.unwrap();
    });
}

/// The bytes the last ALG-030 run reserved: `k = 3` walks from the node of
/// uid 0 over `g`, weighted.
async fn k_shortest_reserved(g: &OracleGraph) -> u64 {
    use super::mem_check::RECORD;
    let (_d, db, s) = loaded(g).await;
    let source =
        crate::test_support::algo::rows(&s, "MATCH (n:V {uid: 0}) RETURN n", Parameters::new())
            .await
            .unwrap()[0][0]
            .clone();
    *RECORD.lock().unwrap() = Some(Vec::new());
    let (text, ps) = call_text(
        "gds.kShortestPath.stream",
        &[],
        &record(&[
            ("sourceNode", source),
            ("k", int(3)),
            ("relationshipWeightProperty", txt("weight")),
        ]),
    );
    crate::test_support::algo::rows(&s, &text, ps)
        .await
        .unwrap();
    let runs = RECORD.lock().unwrap().take().unwrap_or_default();
    db.close().await.unwrap();
    runs.last().expect("the run's figures").reserved
}

/// rmp #224 AC 2: ALG-030's reservation follows its input. On 3 000
/// nodes with 3 000 and 60 000 random weighted edges, the sparse graph
/// reserves less than the dense one, and the dense one less than 64 bytes
/// per edge, its projection included: the unpruned search pushed up to
/// `k` 16-byte entries per edge and reserved each doubling of that heap
/// (measured: 9 533 760 B on the dense graph before, 1 765 440 B after).
#[test]
fn k_shortest_reservation_follows_the_input() {
    current(async {
        use rand::{RngExt, SeedableRng};
        let mut w = rand::rngs::ChaCha8Rng::seed_from_u64(224);
        let mut make = |m: usize| {
            let edges = uniform(224 + m as u64, 3_000, m)
                .into_iter()
                .map(|(a, b)| (a, b, vec![("weight", 0.5 + w.random::<f64>())]))
                .collect();
            graph(3_000, edges)
        };
        let (sparse, dense) = (make(3_000), make(60_000));
        let small = k_shortest_reserved(&sparse).await;
        let large = k_shortest_reserved(&dense).await;
        eprintln!("rmp #224: ALG-030 reserved {small} B (m = 3 000), {large} B (m = 60 000)");
        assert!(small < large, "{small} B, {large} B");
        assert!(large < 64 * 60_000, "{large} B for 60 000 edges");
    });
}

/// The node of uid `u`.
async fn node(s: &Session, u: i64) -> Value {
    let text = "MATCH (n:V) WHERE n.uid = $u RETURN n";
    let mut found =
        crate::test_support::algo::rows(s, text, crate::test_support::algo::param("u", int(u)))
            .await
            .unwrap();
    found.remove(0).remove(0)
}

/// `(target, total cost)` of every row of `proc` from `source`, by target.
async fn distances(s: &Session, proc: &str, config: Value) -> Vec<(i64, u64)> {
    let entry = super::ENTRIES
        .iter()
        .find(|e| e.stream == proc)
        .expect("an entry");
    let at = |c: &str| {
        entry
            .stream_columns
            .iter()
            .position(|x| *x == c)
            .expect("a column")
    };
    let (target, cost) = (at("targetNode"), at("totalCost"));
    let (text, ps) = call_text(proc, &[], &config);
    let (r, _) = timed(s, &text, &ps, Some(Duration::from_secs(60))).await;
    let mut out: Vec<(i64, u64)> = r
        .unwrap_or_else(|e| panic!("{proc} {config:?}: {e}"))
        .iter()
        .map(|row| match (&row[target], &row[cost]) {
            (Value::Int(t), Value::Float(c)) => (*t, c.to_bits()),
            other => panic!("{proc}: {other:?}"),
        })
        .collect();
    out.sort_unstable();
    out
}

crate::test_support::lpg_test! {
    /// rmp #412: delta-stepping reaches the nodes and gives the distances of
    /// Dijkstra where the bucket numbers saturate or lose precision. First the
    /// reported cases, then random graphs with weights from 1e-300 to 1e300
    /// and `delta` from 1e-19 to 1e19, with 1 and 4 workers.
    fn delta_stepping_equals_dijkstra_at_any_scale(ctx) {
        use rand::RngExt;
        const DELTA: &str = "gds.allShortestPaths.delta.stream";
        const DIJKSTRA: &str = "gds.allShortestPaths.dijkstra.stream";
        let chain = |weights: &[f64]| -> OracleGraph {
            let edges = weights
                .iter()
                .enumerate()
                .map(|(i, w)| (i, i + 1, vec![("weight", *w)]))
                .collect();
            graph(weights.len() + 1, edges)
        };
        let mut rng = ctx.stream("graphs");
        let mut cases: Vec<(OracleGraph, Vec<Option<f64>>, Option<usize>)> = vec![
            (chain(&[1e20; 19]), vec![None], Some(20)),
            (chain(&[5e17, 30.0, 1.0]), vec![None], Some(4)),
            (chain(&[1.0; 19]), vec![Some(1e-19)], Some(20)),
        ];
        for _ in 0..6 {
            let (n, m) = (60, 240);
            // Half the graphs mix every magnitude, half stay within a few.
            let span = if rng.random::<bool>() { 300.0 } else { 3.0 };
            let centre = rng.random_range(-(300.0 - span)..=300.0 - span);
            let edges = (0..m)
                .map(|_| {
                    let e = centre + rng.random_range(-span..=span);
                    let w = 10f64.powf(e) * rng.random_range(0.5..1.0);
                    (
                        rng.random_range(0..n),
                        rng.random_range(0..n),
                        vec![("weight", w)],
                    )
                })
                .collect();
            let deltas = (0..3)
                .map(|_| Some(10f64.powf(rng.random_range(-19.0..=19.0))))
                .collect();
            cases.push((graph(n, edges), deltas, None));
        }
        current(async {
            for (i, (g, deltas, reached)) in cases.iter().enumerate() {
                let (_d, db, s) = loaded(g).await;
                let base = record(&[
                    ("sourceNode", node(&s, 0).await),
                    ("relationshipWeightProperty", txt("weight")),
                ]);
                let want = distances(&s, DIJKSTRA, base.clone()).await;
                if let Some(n) = reached {
                    assert_eq!(want.len(), *n, "case {i}");
                }
                for delta in deltas {
                    for workers in [1, 4] {
                        let mut c = crate::test_support::algo::with(&base, "concurrency", int(workers));
                        if let Some(d) = delta {
                            c = crate::test_support::algo::with(&c, "delta", Value::Float(*d));
                        }
                        let got = distances(&s, DELTA, c).await;
                        assert_eq!(
                            got, want,
                            "case {i}, delta {delta:?}, {workers} workers"
                        );
                    }
                }
                db.close().await.unwrap();
            }
        });
    }
}

/// rmp #417: loops whose length is a setting stop at the time limit, and
/// leave no temporary file open.
#[test]
fn loops_of_configured_length_stop_at_the_time_limit() {
    current(async {
        let edges = uniform(417, 40, 160)
            .into_iter()
            .map(|(a, b)| (a, b, vec![("weight", 1.0)]))
            .collect();
        let (_d, db, s) = loaded(&graph(40, edges)).await;
        let limit = Duration::from_millis(500);
        for (proc, config) in [
            (
                "gds.influenceMaximization.celf.stream",
                record(&[
                    ("seedSetSize", int(2)),
                    ("monteCarloSimulations", int(i64::MAX)),
                ]),
            ),
            (
                "gds.randomWalk.stream",
                record(&[("walkLength", int(1_000)), ("walksPerNode", int(i64::MAX))]),
            ),
        ] {
            let (text, ps) = call_text(proc, &[], &config);
            let (r, took) = timed(&s, &text, &ps, Some(limit)).await;
            stopped(proc, r, took, limit);
        }
        db.close().await.unwrap();
    });
}

/// rmp #416, #418: settings whose memory no cap can hold are refused, or
/// bounded by the graph; none aborts the process or panics. The graph is a
/// ring: no walk ends before `walkLength`, and every node hears a label in
/// each superstep. What the random joins of KNN hold does not depend on the
/// edges.
#[test]
fn huge_settings_are_refused_or_bounded() {
    current(async {
        let g = graph(20, (0..20).map(|i| (i, (i + 1) % 20, Vec::new())).collect());
        let (_d, db, s) = loaded(&g).await;
        let limit = Some(Duration::from_secs(20));
        for x in [1_000_000_000_000_000_000, 1 << 62, i64::MAX] {
            for (proc, config) in [
                ("gds.sllpa.stream", record(&[("maxIterations", int(x))])),
                ("gds.randomWalk.stream", record(&[("walkLength", int(x))])),
            ] {
                let (text, ps) = call_text(proc, &[], &config);
                let e = timed(&s, &text, &ps, limit).await.0.expect_err(proc);
                assert!(["51N72", "51N73"].contains(&e.code()), "{proc} at {x}: {e}");
            }
        }
        // KNN: past the number of targets, more random joins change nothing.
        let knn = |joins: i64| {
            record(&[
                ("nodeProperties", txt("uid")),
                ("topK", int(5)),
                ("randomSeed", int(1)),
                ("concurrency", int(1)),
                ("randomJoins", int(joins)),
            ])
        };
        let mut want = None;
        for joins in [20, 1_000_000_000, i64::MAX] {
            let (text, ps) = call_text("gds.knn.stream", &[], &knn(joins));
            let got = timed(&s, &text, &ps, limit).await.0.expect("knn");
            assert_eq!(got.len(), 100, "20 nodes with 5 neighbours each");
            assert_eq!(&got, want.get_or_insert_with(|| got.clone()), "{joins}");
        }
        db.close().await.unwrap();
    });
}
