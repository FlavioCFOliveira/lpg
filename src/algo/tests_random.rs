//! Every algorithm entry on numbered random graphs whose results GDS,
//! NetworkX or an independent program validated (rmp #470).
//!
//! * **Graphs** ([`RandomGraph`]). Graph `i` depends on `i` only: 0 to 14
//!   nodes, self-loops, parallel edges, disconnected parts, nodes without
//!   labels or properties, and one of the weight profiles of [`Weights`]:
//!   positive with ties, zero, negative, NaN, infinite, extreme, missing on
//!   some edges or on all of them.
//! * **Calls** ([`calls`]): the entries with random nodes, orientations,
//!   filters and options, drawn from the same generator.
//! * **Check.** `testdata/expected/random_digests.txt` holds one digest per
//!   graph, over the rows or the GQLSTATUS of each of its calls. A digest
//!   enters the file only after `docs/evidence/golden-validation/validate.py`
//!   accepted every call of its graph, from the dump `super::oracle`
//!   describes: `LPG_ALGO_ORACLE_DUMP=<dir>` writes that dump,
//!   `LPG_ALGO_RANDOM=<first>..<end>` selects other graphs than the default,
//!   and a graph without a digest prints it.

use rand::{RngExt, SeedableRng, rngs::ChaCha8Rng};

use super::oracle::{self, Fnv};
use super::tests_paths::{call_text, current, int, strs, txt};
use crate::test_support::algo::{AllowAll, expected_dir, record, rows};
use crate::test_support::{OWNER, graph_dir, lpg_test, no_flush};
use crate::types::Value;
use crate::{Database, Options, Parameters, Session};

/// The graphs of the committed digests.
const GRAPHS: std::ops::Range<u64> = 0..240;

/// How the edges of a graph get their `weight`, `capacity` and `cost`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Weights {
    /// From six values, so that sums tie.
    Ties,
    /// Uniform in 0.1 to 10.
    Uniform,
    /// Ties, with zeros.
    Zeros,
    /// Integers, stored as INT64.
    Integers,
    /// Ties, one in four negative.
    Negative,
    /// Ties, some edges without the properties.
    Missing,
    /// Ties, some NaN.
    Nan,
    /// Ties, some infinite, of either sign.
    Infinite,
    /// The largest and the smallest finite numbers.
    Extreme,
    /// No edge has the properties.
    Absent,
}

const PROFILES: [Weights; 16] = [
    Weights::Ties,
    Weights::Uniform,
    Weights::Zeros,
    Weights::Integers,
    Weights::Negative,
    Weights::Missing,
    Weights::Ties,
    Weights::Nan,
    Weights::Uniform,
    Weights::Infinite,
    Weights::Zeros,
    Weights::Ties,
    Weights::Extreme,
    Weights::Uniform,
    Weights::Absent,
    Weights::Integers,
];

impl Weights {
    fn draw(self, r: &mut ChaCha8Rng) -> Value {
        let tie = [0.5, 1.0, 1.5, 2.0, 2.25, 3.0][r.random_range(0..6usize)];
        let some = r.random_range(0..4u32) == 0;
        match self {
            Weights::Uniform => Value::Float(r.random_range(0.1..10.0)),
            Weights::Integers => int(r.random_range(1..9)),
            Weights::Zeros if some => Value::Float(0.0),
            Weights::Negative if some => Value::Float(-tie),
            Weights::Nan if some => Value::Float(f64::NAN),
            Weights::Infinite if some => Value::Float(if r.random_range(0..3u32) == 0 {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            }),
            Weights::Extreme if some => Value::Float(
                [f64::MAX, f64::MIN_POSITIVE, 5e-324, 1e300][r.random_range(0..4usize)],
            ),
            Weights::Missing if some => Value::Null,
            Weights::Absent => Value::Null,
            _ => Value::Float(tie),
        }
    }
}

/// A database with one numbered random graph (module documentation).
struct RandomGraph {
    _dir: tempfile::TempDir,
    db: Database,
    s: Session,
    nodes: Vec<u64>,
    r: ChaCha8Rng,
}

impl RandomGraph {
    async fn new(i: u64) -> RandomGraph {
        let mut r = ChaCha8Rng::seed_from_u64(0x470_0000 + i);
        let n = match i % 24 {
            0 => 0,
            1 => 1,
            2 => 2,
            _ => r.random_range(3..15usize),
        };
        let weights = PROFILES[(i / 3 % 16) as usize];
        // Edges join nodes of one half only in every third graph.
        let halves = i.is_multiple_of(3);
        let m = if n == 0 {
            0
        } else {
            r.random_range(0..=n * 5 / 2)
        };
        let mut parts = Vec::new();
        let mut ps = Parameters::new();
        for v in 0..n {
            let label = ["", ":A", ":B", ":A&B"][r.random_range(0..4usize)];
            let mut fields = vec![format!("uid: {v}")];
            // Every eighth graph has nodes without the other properties.
            if i % 8 != 5 || r.random_range(0..4u32) != 0 {
                let x = [
                    r.random_range(-9.0..9.0),
                    r.random_range(-9.0..9.0),
                    r.random_range(-9.0..9.0),
                ];
                ps.insert(
                    format!("v{v}"),
                    Value::List(x.iter().map(|x| Value::Float(*x)).collect()),
                );
                fields.push(format!(
                    "vec: $v{v}, lat: {:e}, lng: {:e}, p: {:e}, c: {}, seed: {}",
                    r.random_range(-60.0..60.0),
                    r.random_range(-170.0..170.0),
                    r.random_range(0..9u32),
                    r.random_range(0..4u32),
                    r.random_range(0..5u32),
                ));
            }
            parts.push(format!("(n{v}{label} {{{}}})", fields.join(", ")));
        }
        let mut last = (0, 0);
        for e in 0..m {
            let a = r.random_range(0..n);
            let b = match r.random_range(0..10u32) {
                0 => a,
                _ if halves => (a % 2 + 2 * r.random_range(0..n)) % (n + n % 2),
                _ => r.random_range(0..n),
            };
            let (a, b) = if e > 0 && r.random_range(0..8u32) == 0 {
                last
            } else {
                (a, if b < n { b } else { a })
            };
            last = (a, b);
            let ty = if r.random_range(0..3u32) == 0 {
                "C"
            } else {
                "D"
            };
            let mut fields = Vec::new();
            for key in ["weight", "capacity", "cost"] {
                let x = weights.draw(&mut r);
                if x != Value::Null {
                    ps.insert(format!("{key}{e}"), x);
                    fields.push(format!("{key}: ${key}{e}"));
                }
            }
            parts.push(format!("(n{a})-[:{ty} {{{}}}]->(n{b})", fields.join(", ")));
        }
        let dir = graph_dir();
        let db = Database::create(
            dir.path(),
            no_flush(),
            32 << 20,
            OWNER,
            Options::new(std::sync::Arc::new(AllowAll)),
        )
        .await
        .expect("create");
        let s = db.session(OWNER, None, None).await.expect("session");
        if n > 0 {
            let text = format!("INSERT {}", parts.join(", ").replace(" {}", ""));
            rows(&s, &text, ps).await.expect("the random graph");
        }
        let nodes = rows(
            &s,
            "MATCH (n) RETURN n, n.uid AS u ORDER BY u",
            Parameters::new(),
        )
        .await
        .expect("the nodes")
        .iter()
        .map(|r| match r[0] {
            Value::Node(id) => id,
            ref other => panic!("a node: {other:?}"),
        })
        .collect();
        RandomGraph {
            _dir: dir,
            db,
            s,
            nodes,
            r,
        }
    }

    fn node(&mut self) -> Value {
        let i = self.r.random_range(0..self.nodes.len());
        Value::Node(self.nodes[i])
    }

    /// One to `most` distinct nodes, in identifier order.
    fn some(&mut self, most: usize) -> Value {
        let k = self.r.random_range(1..=most);
        let mut xs: Vec<u64> = (0..k)
            .map(|_| self.nodes[self.r.random_range(0..self.nodes.len())])
            .collect();
        xs.sort_unstable();
        xs.dedup();
        Value::List(xs.into_iter().map(Value::Node).collect())
    }

    fn one_of(&mut self, p: u32) -> bool {
        self.r.random_range(0..p) == 0
    }
}

/// One call: the procedure, its positional arguments and its configuration
/// (`None` for a function).
type Call = (&'static str, Vec<Value>, Option<Vec<(&'static str, Value)>>);

/// The calls of graph `g` (module documentation).
fn calls(g: &mut RandomGraph) -> Vec<Call> {
    let mut out: Vec<Call> = Vec::new();
    let empty = g.nodes.is_empty();
    // Entries that take an orientation, with an optional weight.
    let mut oriented = |g: &mut RandomGraph,
                        proc: &'static str,
                        weighted: bool,
                        mut c: Vec<(&'static str, Value)>| {
        let o = ["NATURAL", "NATURAL", "REVERSE", "UNDIRECTED"][g.r.random_range(0..4usize)];
        if o != "NATURAL" {
            c.push(("orientation", txt(o)));
        }
        if weighted && !g.one_of(3) {
            c.push(("relationshipWeightProperty", txt("weight")));
        }
        if g.one_of(6) {
            c.push(("relationshipTypes", txt("D")));
        }
        if g.one_of(8) {
            c.push(("nodeLabels", txt("A")));
        }
        out.push((proc, vec![], Some(c)));
    };
    for proc in [
        "gds.dag.topologicalSort.stream",
        "gds.closeness.harmonic.stream",
        "gds.condensation.stream",
        "gds.girth.stream",
        "gds.isTournament.stream",
        "gds.transitiveClosure.stream",
        "gds.transitiveReduction.stream",
        "gds.greedyFeedbackArcSet.stream",
        "gds.elementaryCircuits.stream",
        "gds.k1coloring.stream",
    ] {
        oriented(g, proc, false, vec![]);
    }
    oriented(
        g,
        "gds.dag.topologicalSort.stream",
        false,
        vec![("computeMaxDistanceFromSource", Value::Bool(true))],
    );
    for proc in [
        "gds.johnson.stream",
        "gds.floydWarshall.stream",
        "gds.allShortestPaths.stream",
        "gds.dag.longestPath.stream",
        "gds.degree.stream",
        "gds.betweenness.stream",
        "gds.eigenvector.stream",
        "gds.pageRank.stream",
        "gds.articleRank.stream",
        "gds.hits.stream",
        "gds.eccentricity.stream",
        "gds.laplacianMatrix.stream",
        "gds.louvain.stream",
        "gds.labelPropagation.stream",
        "gds.modularityOptimization.stream",
        "gds.nodeSimilarity.stream",
        "gds.wcc.stream",
    ] {
        oriented(g, proc, true, vec![]);
    }
    for proc in ["gds.modularity.stream", "gds.conductance.stream"] {
        oriented(g, proc, true, vec![("communityProperty", txt("c"))]);
    }
    let wf = g.one_of(2);
    oriented(
        g,
        "gds.closeness.stream",
        false,
        vec![("useWassermanFaust", Value::Bool(wf))],
    );
    let consecutive = g.one_of(2);
    oriented(
        g,
        "gds.scc.stream",
        false,
        vec![("consecutiveIds", Value::Bool(consecutive))],
    );
    oriented(
        g,
        "gds.wcc.stream",
        false,
        vec![("seedProperty", txt("seed"))],
    );
    oriented(
        g,
        "gds.wcc.stream",
        false,
        vec![
            ("relationshipWeightProperty", txt("weight")),
            ("threshold", Value::Float(1.5)),
        ],
    );
    let scaler = [
        "MinMax", "Mean", "Max", "L1Norm", "L2Norm", "Log", "StdScore",
    ][g.r.random_range(0..7usize)];
    let damping = Value::Float([0.0, 0.5, 0.85, 0.95][g.r.random_range(0..4usize)]);
    let iterations = int(g.r.random_range(1..40));
    for proc in ["gds.pageRank.stream", "gds.articleRank.stream"] {
        oriented(
            g,
            proc,
            true,
            vec![
                ("dampingFactor", damping.clone()),
                ("maxIterations", iterations.clone()),
                ("scaler", txt(scaler)),
            ],
        );
    }
    let metric = ["OVERLAP", "COSINE"][g.r.random_range(0..2usize)];
    let top = int(g.r.random_range(1..4));
    oriented(
        g,
        "gds.nodeSimilarity.stream",
        true,
        vec![("similarityMetric", txt(metric)), ("topK", top.clone())],
    );
    oriented(
        g,
        "gds.maxkcut.stream",
        true,
        vec![("k", int(3)), ("randomSeed", int(7))],
    );
    if !empty {
        let (s, t) = (g.node(), g.node());
        let targets = g.some(3);
        for proc in [
            "gds.bfs.stream",
            "gds.dfs.stream",
            "gds.dominatorsSimpleFast.stream",
            "gds.unweightedShortestPaths.stream",
        ] {
            oriented(g, proc, false, vec![("sourceNode", s.clone())]);
        }
        for proc in ["gds.bfs.stream", "gds.dfs.stream"] {
            let d = int(g.r.random_range(0..4));
            oriented(
                g,
                proc,
                false,
                vec![("sourceNode", s.clone()), ("maxDepth", d)],
            );
            oriented(
                g,
                proc,
                false,
                vec![("sourceNode", s.clone()), ("targetNodes", targets.clone())],
            );
        }
        for proc in [
            "gds.allShortestPaths.dijkstra.stream",
            "gds.allShortestPaths.delta.stream",
            "gds.bellmanFord.stream",
            "gds.spfa.stream",
            "gds.findNegativeCycle.stream",
            "gds.steinerTree.stream",
        ] {
            oriented(g, proc, true, vec![("sourceNode", s.clone())]);
        }
        let k = int(g.r.random_range(1..4));
        oriented(
            g,
            "gds.kShortestPath.stream",
            true,
            vec![("sourceNode", s.clone()), ("k", k)],
        );
        oriented(
            g,
            "gds.steinerTree.stream",
            true,
            vec![("sourceNode", s.clone()), ("targetNodes", targets.clone())],
        );
        for proc in ["gds.pageRank.stream", "gds.eigenvector.stream"] {
            oriented(g, proc, true, vec![("sourceNodes", targets.clone())]);
        }
        let pair = || vec![("sourceNode", s.clone()), ("targetNode", t.clone())];
        oriented(g, "gds.hasPathConnecting.stream", false, pair());
        for proc in [
            "gds.shortestPath.dijkstra.stream",
            "gds.bidirectionalDijkstra.stream",
            "gds.allShortestPathsBetweenNodes.stream",
        ] {
            oriented(g, proc, true, pair());
        }
        for k in [1, 4] {
            let mut c = pair();
            c.push(("k", int(k)));
            oriented(g, "gds.shortestPath.yens.stream", true, c);
        }
        let mut c = pair();
        c.push(("latitudeProperty", txt("lat")));
        c.push(("longitudeProperty", txt("lng")));
        oriented(g, "gds.shortestPath.astar.stream", true, c);
        oriented(
            g,
            "gds.countSpanningTrees.stream",
            false,
            vec![("rootNode", s.clone())],
        );
        let sources = g.some(2);
        oriented(
            g,
            "gds.maxFlow.stream",
            false,
            vec![
                ("sourceNodes", sources.clone()),
                ("targetNodes", targets.clone()),
                ("capacityProperty", txt("capacity")),
            ],
        );
        oriented(
            g,
            "gds.maxFlow.minCost.stream",
            false,
            vec![
                ("sourceNodes", sources),
                ("targetNodes", targets.clone()),
                ("capacityProperty", txt("capacity")),
                ("costProperty", txt("cost")),
            ],
        );
    }
    // Entries that fix the orientation.
    for proc in [
        "gds.seidel.stream",
        "gds.connectedComponents.stream",
        "biconnected_components.get",
        "gds.articulationPoints.stream",
        "gds.bridges.stream",
        "gds.kcore.stream",
        "gds.triangleCount.stream",
        "gds.triangles",
        "gds.localClusteringCoefficient.stream",
        "gds.maximumMatching.stream",
        "bipartite_matching.max",
        "gds.maximalCliques.stream",
        "gds.cliqueCounting.stream",
        "graph_coloring.color_graph",
        "gds.dsaturColoring.stream",
        "gds.isBipartiteUndirected.stream",
        "cycles.get",
    ] {
        let mut c = Vec::new();
        if g.one_of(6) {
            c.push(("relationshipTypes", txt("C")));
        }
        out.push((proc, vec![], Some(c)));
    }
    let weight =
        |g: &mut RandomGraph| (!g.one_of(3)).then(|| ("relationshipWeightProperty", txt("weight")));
    let mut c = vec![("prizeProperty", txt("p"))];
    c.extend(weight(g));
    out.push(("gds.prizeSteinerTree.stream", vec![], Some(c)));
    let mut c = vec![("randomSeed", int(7))];
    c.extend(weight(g));
    out.push(("gds.leiden.stream", vec![], Some(c)));
    if !empty {
        let (s, t) = (g.node(), g.node());
        for objective in ["minimum", "maximum"] {
            let mut c = vec![("sourceNode", s.clone()), ("objective", txt(objective))];
            c.extend(weight(g));
            out.push(("gds.spanningTree.stream", vec![], Some(c)));
        }
        let hops = int(g.r.random_range(1..4));
        for proc in ["neighbors.at_hop", "neighbors.by_hop"] {
            out.push((proc, vec![s.clone(), strs(&[]), hops.clone()], Some(vec![])));
        }
        for proc in ["graph_util.ancestors", "graph_util.descendants"] {
            out.push((proc, vec![s.clone()], Some(vec![])));
        }
        out.push((
            "algo.all_simple_paths",
            vec![s.clone(), t.clone(), strs(&["D"]), int(4)],
            Some(vec![]),
        ));
        for f in [
            "gds.linkprediction.adamicAdar",
            "gds.linkprediction.commonNeighbors",
            "gds.linkprediction.preferentialAttachment",
            "gds.linkprediction.resourceAllocation",
            "gds.linkprediction.totalNeighbors",
        ] {
            let direction = ["BOTH", "OUTGOING", "INCOMING"][g.r.random_range(0..3usize)];
            let mut c = vec![("direction", txt(direction))];
            if g.one_of(3) {
                c.push(("relationshipQuery", txt("D")));
            }
            out.push((f, vec![s.clone(), t.clone(), record(&c)], None));
        }
        out.push((
            "gds.linkprediction.sameCommunity",
            vec![s.clone(), t, txt("c")],
            None,
        ));
        let (least, most) = (g.r.random_range(0..2), g.r.random_range(1..4));
        out.push((
            "gds.pathExpand.stream",
            vec![],
            Some(vec![
                ("start", s.clone()),
                ("relationships", strs(&[])),
                ("labels", strs(&[])),
                ("minHops", int(least)),
                ("maxHops", int(most)),
            ]),
        ));
        let mut c = vec![("startNode", s), ("maxHops", int(most))];
        if g.one_of(3) {
            c.push(("relationshipFilter", strs(&["D>"])));
        }
        for proc in ["gds.pathSubgraphNodes.stream", "gds.pathSubgraphAll.stream"] {
            out.push((proc, vec![], Some(c.clone())));
        }
        out.push((
            "katz_centrality.get",
            vec![Value::Float(0.05), Value::Float(1e-6)],
            Some(vec![]),
        ));
    }
    for filter in ["sourceNodeFilter", "targetNodeFilter"] {
        let mut c = vec![(filter, txt("B")), ("topK", top.clone())];
        c.extend(weight(g));
        out.push(("gds.nodeSimilarity.filtered.stream", vec![], Some(c)));
    }
    let other = || vec![("nodeLabels", txt("A")), ("otherNodeLabels", txt("B"))];
    for proc in ["gds.isIsomorphic.stream", "gds.isIsomorphicSubgraph.stream"] {
        out.push((proc, vec![], Some(other())));
        out.push((proc, vec![], Some(vec![("otherNodeLabels", txt("A"))])));
    }
    let degrees = (0..g.r.random_range(0..7u32)).map(|_| int(g.r.random_range(0..5)));
    let degrees = Value::List(degrees.collect());
    out.push((
        "gds.isDegreeSequenceGraphlike.stream",
        vec![],
        Some(vec![("degreeSequence", degrees)]),
    ));
    let n = g.r.random_range(1..6u32);
    let mut vector = |special: bool| {
        let mut x = || match g.r.random_range(0..12u32) {
            0 if special => f64::NAN,
            1 if special => f64::INFINITY,
            2 => 0.0,
            k if k < 7 => f64::from(k) - 4.0,
            _ => g.r.random_range(-9.0..9.0),
        };
        Value::List((0..n).map(|_| Value::Float(x())).collect())
    };
    for f in [
        "gds.similarity.cosine",
        "gds.similarity.euclidean",
        "gds.similarity.euclideanDistance",
        "gds.similarity.jaccard",
        "gds.similarity.overlap",
        "gds.similarity.pearson",
    ] {
        for special in [false, true] {
            out.push((f, vec![vector(special), vector(special)], None));
        }
    }
    out
}

/// The digests of `random_digests.txt`, by graph number.
fn recorded() -> std::collections::BTreeMap<u64, u64> {
    std::fs::read_to_string(expected_dir().join("random_digests.txt"))
        .expect("the digests of the random graphs")
        .lines()
        .map(|l| {
            let (i, d) = l.split_once(' ').expect("a graph and a digest");
            (
                i.parse().expect("a graph number"),
                u64::from_str_radix(d, 16).expect("a digest"),
            )
        })
        .collect()
}

/// Runs the calls of graph `i`; returns the digest of their outcomes.
async fn run(i: u64) -> u64 {
    let mut g = RandomGraph::new(i).await;
    oracle::case(&format!("random {i}"));
    let mut h = Fnv::default();
    for (k, (proc, args, config)) in calls(&mut g).into_iter().enumerate() {
        let (text, ps) = match &config {
            Some(c) => call_text(proc, &args, &record(c)),
            None => {
                let names: Vec<String> = (0..args.len()).map(|i| format!("$a{i}")).collect();
                let ps = args
                    .iter()
                    .enumerate()
                    .map(|(i, a)| (format!("a{i}"), a.clone()))
                    .collect();
                (format!("CALL {proc}({})", names.join(", ")), ps)
            }
        };
        let out = rows(&g.s, &text, ps).await;
        let outcome = out.as_deref().map_err(crate::Error::code);
        assert!(
            !matches!(outcome, Err(c) if c.starts_with("50N")),
            "graph {i}, {proc} {config:?}: {outcome:?}"
        );
        if config.is_none() {
            // A function reads no projection, so no run of it is dumped.
            oracle::dump(
                proc,
                i << 16 | k as u64,
                &record(&[]),
                &args,
                out.as_deref(),
            );
        }
        h.bytes(format!("{proc} {outcome:?}").as_bytes());
    }
    g.db.close().await.expect("close");
    h.finish()
}

/// The graphs of `GRAPHS` whose number is `part` modulo 4.
fn check(part: u64) {
    let recorded = recorded();
    let range = match std::env::var("LPG_ALGO_RANDOM") {
        Ok(v) => {
            let (a, b) = v.split_once("..").expect("<first>..<end>");
            a.parse().expect("a number")..b.parse().expect("a number")
        }
        Err(_) => GRAPHS,
    };
    current(async {
        let mut wrong = Vec::new();
        for i in range.filter(|i| i % 4 == part) {
            let d = run(i).await;
            match recorded.get(&i) {
                Some(want) if *want == d => {}
                Some(_) => wrong.push(i),
                None => println!("random digest: {i} {d:016x}"),
            }
        }
        assert!(
            wrong.is_empty(),
            "the rows of the random graphs {wrong:?} changed: validate them again \
             (module documentation)"
        );
    });
}

lpg_test! {
    /// rmp #470: the rows of every entry on a quarter of the random graphs
    /// are the validated ones (module documentation).
    fn random_graphs_0(_ctx) {
        check(0);
    }
}

lpg_test! {
    /// As [`random_graphs_0`], on another quarter.
    fn random_graphs_1(_ctx) {
        check(1);
    }
}

lpg_test! {
    /// As [`random_graphs_0`], on another quarter.
    fn random_graphs_2(_ctx) {
        check(2);
    }
}

lpg_test! {
    /// As [`random_graphs_0`], on another quarter.
    fn random_graphs_3(_ctx) {
        check(3);
    }
}
