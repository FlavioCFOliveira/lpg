//! The exit check of Sprint 5 (rmp #70): every one of the 97 inventory
//! entries in one place, on one graph.
//!
//! [`all_97_entries_meet_the_exit_conditions`] checks, for each entry:
//!
//! * **Registration** (FR-ALG-001, FR-ALG-005): every algorithm routine
//!   of the registry is in the table below and every table row is
//!   registered; the table covers the 97 inventory numbers.
//! * **Classification** (FR-ALG-006): [`Entry::parallel`](super::Entry)
//!   equals the parallel column of `algorithm-entries.md`.
//! * **Determinism** (TS-25): bit-equal rows at `concurrency` 1 to 16,
//!   twice each.
//! * **Workers** (FR-ALG-006): a parallel entry starts exactly
//!   `min(concurrency, 11)` workers, so one at `concurrency` 1 and more
//!   than one and at most `concurrency` above it; any other entry at most
//!   one.
//! * **`CALL` and the Rust API** (FR-ALG-002): equal rows in one
//!   transaction, so on one snapshot.
//! * **Memory cap** (FR-ALG-004): under a 4 KiB transaction memory limit,
//!   which a streaming `MATCH` of the 11 nodes stays within (a blocking
//!   operator reserves 128 KiB chunks, `CHUNK`), the entry fails with
//!   51N73 and aborts the transaction (25N05 afterwards). A projection's
//!   first array reserves at least 1 024 elements (`mem.rs`), above the
//!   limit. The 12 functions build no projection and are left out.
//!
//! The graph has 11 nodes, so every projection of all nodes has 11
//! one-node blocks (`sched.rs`).
//!
//! [`rounds_against_the_references`] pins the round counts of ALG-106 and
//! ALG-176 against GDS's; [`the_documented_entries_are_the_registered_ones`]
//! checks the FR-ALG-001 table of `Session::run_algorithm` against the
//! registry. Graph data lives under `/tmp/lpgram` (CLAUDE.md).

use std::collections::BTreeSet;
use std::sync::Arc;

use super::tests_paths::{call_text, current, int, strs, txt};
use crate::test_support::algo::{AllowAll, drain, first_difference, record, rows};
use crate::test_support::{OWNER, graph_dir, no_flush};
use crate::types::Value;
use crate::{Database, Options, Parameters, Session, TransactionOptions};

/// The 97 entries of the inventory (`algorithm-entries.md`).
const INVENTORY: [u16; 97] = [
    1, 2, 3, 4, 6, 7, 8, 9, 11, 13, 14, 15, 18, 19, 20, 21, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32,
    34, 35, 38, 39, 40, 41, 42, 43, 44, 45, 59, 61, 62, 63, 64, 65, 76, 77, 78, 80, 81, 82, 83, 84,
    85, 86, 89, 90, 91, 93, 105, 106, 107, 112, 113, 114, 115, 116, 117, 120, 121, 123, 128, 143,
    147, 149, 151, 153, 154, 155, 157, 161, 163, 169, 171, 173, 174, 176, 177, 178, 180, 181, 187,
    188, 189, 190, 194, 203, 204, 205, 206,
];

/// The 38 parallel entries (`algorithm-entries.md` Parallel
/// classification).
const PARALLEL: [u16; 38] = [
    1, 6, 7, 19, 23, 24, 27, 29, 32, 34, 35, 38, 39, 40, 42, 43, 44, 45, 59, 61, 62, 63, 64, 65,
    78, 80, 81, 82, 83, 93, 105, 106, 120, 121, 153, 155, 171, 176,
];

/// The nodes of the exit graph.
const NODES: usize = 11;

/// The edges of the exit graph (`Graph`).
const EDGES: [(usize, usize, &str, f64); 22] = [
    (0, 1, "D", 1.5),
    (0, 2, "D", 2.25),
    (1, 2, "D", 0.75),
    (1, 3, "D", 3.0),
    (2, 3, "D", 1.25),
    (2, 4, "D", 4.5),
    (3, 4, "D", 1.0),
    (3, 5, "D", 2.5),
    (4, 5, "D", 1.75),
    (4, 6, "D", 3.25),
    (5, 6, "D", 0.5),
    (5, 7, "D", 2.0),
    (6, 7, "D", 1.125),
    (6, 8, "D", 2.75),
    (7, 8, "D", 0.625),
    (7, 9, "D", 3.5),
    (8, 9, "D", 1.375),
    (0, 9, "D", 9.0),
    (9, 0, "C", 2.0),
    (5, 3, "C", 1.0),
    (8, 6, "C", 0.875),
    (9, 10, "D", 1.0),
];

/// The transaction memory limit of the over-cap check.
const LIMIT: u64 = 4096;

/// One call of the table: the inventory number, the routine, its
/// positional arguments and its configuration (none: a function without
/// a configuration parameter).
#[derive(Clone)]
pub(super) struct Call {
    pub(super) alg: u16,
    pub(super) proc: &'static str,
    pub(super) args: Vec<Value>,
    pub(super) config: Option<Value>,
}

/// The exit graph: 11 nodes `(:G:A)` (uids 0 to 4) and `(:G:B)` (5 to
/// 10) with `lat`, `lng`, `vec`, `p` and `c`; 19 edges `:D` from a lower
/// to a higher uid (a DAG; node 10 hangs from node 9 by a bridge) and 3
/// edges `:C` back (a matching, so bipartite), each with `weight`,
/// `capacity`, `cost` and `neg` (`weight`, but −20 on 9 → 0, which closes
/// a negative cycle).
pub(super) struct Graph {
    _dir: tempfile::TempDir,
    db: Database,
    pub(super) s: Session,
    ids: Vec<Value>,
    key: String,
}

impl Graph {
    pub(super) async fn new() -> Graph {
        Graph::with_edges(
            &EDGES,
            NODES,
            |a, b, w| if (a, b) == (9, 0) { -20.0 } else { w },
        )
        .await
    }

    /// A graph of `nodes` nodes of the exit graph's schema (uid, lat,
    /// lng, vec, p, c; nodes past the eleventh repeat the first eleven's
    /// values, shifted) with `edges`; `neg` gives an edge's `neg`
    /// property from its endpoints and weight.
    async fn with_edges(
        edges: &[(usize, usize, &str, f64)],
        nodes: usize,
        neg: impl Fn(usize, usize, f64) -> f64,
    ) -> Graph {
        let dir = graph_dir();
        let db = Database::create(
            dir.path(),
            no_flush(),
            32 << 20,
            OWNER,
            Options::new(Arc::new(AllowAll)),
        )
        .await
        .expect("create");
        let s = db.session(OWNER, None, None).await.expect("session");
        let lat = [
            38.712, 38.719, 38.731, 38.705, 38.744, 38.751, 38.698, 38.737, 38.726, 38.709, 38.716,
        ];
        let lng = [
            -9.139, -9.151, -9.127, -9.162, -9.144, -9.118, -9.133, -9.171, -9.109, -9.156, -9.148,
        ];
        let vec = [
            [0.0, 0.3],
            [0.4, 0.1],
            [0.2, 0.9],
            [1.1, 0.5],
            [0.7, 1.3],
            [10.2, 9.8],
            [9.6, 10.4],
            [10.9, 10.1],
            [9.9, 9.3],
            [10.5, 11.0],
            [10.1, 10.7],
        ];
        let prize = [3.0, 1.0, 4.0, 1.5, 5.0, 9.0, 2.0, 6.0, 5.5, 3.5, 2.5];
        let mut parts = Vec::new();
        let mut ps = Parameters::new();
        for k in 0..nodes {
            // Nodes past the eleventh repeat the first eleven's values,
            // shifted.
            let i = k % 11;
            let shift = (k / 11) as f64;
            let label = if i < 5 { "G&A" } else { "G&B" };
            parts.push(format!(
                "(n{k}:{label} {{uid: {k}, lat: {:e}, lng: {:e}, vec: $v{k}, p: {:e}, c: {}}})",
                lat[i] + shift * 0.01,
                lng[i] - shift * 0.01,
                prize[i] + shift,
                usize::from(i >= 5)
            ));
            ps.insert(
                format!("v{k}"),
                Value::List(
                    vec![
                        Value::Float(vec[i][0] + shift),
                        Value::Float(vec[i][1] - shift),
                    ]
                    .into(),
                ),
            );
        }
        for (i, (a, b, t, w)) in edges.iter().enumerate() {
            parts.push(format!(
                "(n{a})-[:{t} {{weight: {w:e}, neg: {:e}, capacity: {}, cost: {}}}]->(n{b})",
                neg(*a, *b, *w),
                (i * 3) % 7 + 1,
                (i * 5) % 4 + 1
            ));
        }
        rows(&s, &format!("INSERT {}", parts.join(", ")), ps)
            .await
            .expect("insert the exit graph");
        let ids = rows(
            &s,
            "MATCH (n) RETURN n, n.uid AS u ORDER BY u",
            Parameters::new(),
        )
        .await
        .expect("the nodes")
        .into_iter()
        .map(|r| r[0].clone())
        .collect();
        let key = db.engine_handle().core().location.display().to_string();
        Graph {
            _dir: dir,
            db,
            s,
            ids,
            key,
        }
    }
    pub(super) fn n(&self, i: usize) -> Value {
        self.ids[i].clone()
    }

    fn nodes(&self, is: &[usize]) -> Value {
        Value::List(is.iter().map(|i| self.n(*i)).collect::<Vec<_>>().into())
    }

    /// The rows of one call in transaction `tx`: the stream rows, or for
    /// the write mode of ALG-149 the summary columns other than the
    /// `…Millis` times and `configuration` (which echoes `concurrency`),
    /// followed by each node's written property.
    async fn rows_in(
        &self,
        tx: &crate::Transaction,
        call: &Call,
        config: Option<&Value>,
        by_api: bool,
    ) -> Result<Vec<Vec<Value>>, crate::Error> {
        let stream = if by_api {
            let r = crate::proc::Registry::with_builtins();
            let params = r
                .get(call.proc)
                .expect("registered")
                .get()
                .sig
                .params
                .clone();
            let mut ps = Parameters::new();
            for (p, a) in params.iter().zip(&call.args) {
                ps.insert(p.name.clone(), a.clone());
            }
            if let Some(c) = config {
                ps.insert("configuration".to_string(), c.clone());
            }
            tx.run_algorithm(call.proc, ps).await?
        } else {
            let (text, ps) = text_of(call, config);
            tx.execute(&text, ps).await?
        };
        let mut out = drain(stream).await?;
        if call.proc.ends_with(".write") {
            let columns = super::ENTRIES
                .iter()
                .find(|e| e.write == Some(call.proc))
                .expect("a write entry")
                .write_columns;
            for r in &mut out {
                *r = r
                    .iter()
                    .zip(columns)
                    .filter(|(_, c)| !c.ends_with("Millis") && **c != "configuration")
                    .map(|(v, _)| v.clone())
                    .collect();
            }
            out.extend(
                drain(
                    tx.execute(
                        "MATCH (n) RETURN n.uid AS u, n.exit AS x ORDER BY u",
                        Parameters::new(),
                    )
                    .await?,
                )
                .await?,
            );
        }
        Ok(out)
    }

    /// The rows of one call at `concurrency` `c` (none: a function) in a
    /// transaction rolled back afterwards, with the workers it started
    /// (none counted as one: the statement's thread).
    async fn run(&self, call: &Call, c: Option<usize>) -> (Vec<Vec<Value>>, usize) {
        let config = call.config.as_ref().map(|cfg| match c {
            Some(c) => crate::test_support::algo::with(cfg, "concurrency", int(c as i64)),
            None => cfg.clone(),
        });
        super::sched::probe::take(&self.key);
        let tx = self.s.begin(TransactionOptions::default()).await.unwrap();
        let out = self
            .rows_in(&tx, call, config.as_ref(), false)
            .await
            .unwrap_or_else(|e| panic!("ALG-{:03} {}: {e}", call.alg, call.proc));
        tx.rollback().await.unwrap();
        let w = super::sched::probe::take(&self.key).unwrap_or(1);
        (out, w)
    }
}

/// The statement of a call: [`call_text`] for a routine with a
/// configuration, else its positional arguments only.
pub(super) fn text_of(call: &Call, config: Option<&Value>) -> (String, Parameters) {
    match config {
        Some(c) => call_text(call.proc, &call.args, c),
        None => {
            let mut ps = Parameters::new();
            let names: Vec<String> = (0..call.args.len()).map(|i| format!("$a{i}")).collect();
            for (i, a) in call.args.iter().enumerate() {
                ps.insert(format!("a{i}"), a.clone());
            }
            (format!("CALL {}({})", call.proc, names.join(", ")), ps)
        }
    }
}

/// The table: one call per routine (module documentation).
pub(super) fn table(g: &Graph) -> Vec<Call> {
    let r = |pairs: &[(&str, Value)]| Some(record(pairs));
    let w = || ("relationshipWeightProperty", txt("weight"));
    let dag = || ("relationshipTypes", txt("D"));
    let src = || ("sourceNode", g.n(0));
    let dst = || ("targetNode", g.n(9));
    let seed = || ("randomSeed", int(7));
    let call = |alg: u16, proc: &'static str, args: Vec<Value>, config: Option<Value>| Call {
        alg,
        proc,
        args,
        config,
    };
    let v1 = Value::List(vec![Value::Float(1.0), Value::Float(2.0), Value::Float(3.5)].into());
    let v2 = Value::List(vec![Value::Float(2.0), Value::Float(0.5), Value::Float(3.0)].into());
    let pair =
        |proc: &'static str, alg: u16| call(alg, proc, vec![g.n(0), g.n(3), record(&[])], None);
    let mut t = vec![
        call(1, "gds.bfs.stream", vec![], r(&[src()])),
        call(2, "gds.dfs.stream", vec![], r(&[src()])),
        call(
            3,
            "neighbors.at_hop",
            vec![g.n(0), strs(&[]), int(2)],
            r(&[]),
        ),
        call(
            3,
            "neighbors.by_hop",
            vec![g.n(0), strs(&[]), int(2)],
            r(&[]),
        ),
        call(
            4,
            "gds.pathExpand.stream",
            vec![],
            r(&[
                ("start", g.n(0)),
                ("relationships", strs(&[])),
                ("labels", strs(&[])),
                ("minHops", int(0)),
                ("maxHops", int(2)),
            ]),
        ),
        call(
            4,
            "gds.pathSubgraphNodes.stream",
            vec![],
            r(&[("startNode", g.n(0))]),
        ),
        call(
            4,
            "gds.pathSubgraphAll.stream",
            vec![],
            r(&[("startNode", g.n(0))]),
        ),
        call(
            6,
            "gds.randomWalk.stream",
            vec![],
            r(&[("walkLength", int(4)), ("walksPerNode", int(2)), seed()]),
        ),
        call(7, "gds.dag.topologicalSort.stream", vec![], r(&[dag()])),
        call(8, "graph_util.ancestors", vec![g.n(9)], r(&[])),
        call(8, "graph_util.descendants", vec![g.n(0)], r(&[])),
        call(
            9,
            "gds.hasPathConnecting.stream",
            vec![],
            r(&[src(), dst()]),
        ),
        call(11, "gds.dominatorsSimpleFast.stream", vec![], r(&[src()])),
        call(
            13,
            "gds.unweightedShortestPaths.stream",
            vec![],
            r(&[src()]),
        ),
        call(
            14,
            "gds.shortestPath.dijkstra.stream",
            vec![],
            r(&[src(), dst(), w()]),
        ),
        call(
            14,
            "gds.allShortestPaths.dijkstra.stream",
            vec![],
            r(&[src(), w()]),
        ),
        call(
            15,
            "gds.bidirectionalDijkstra.stream",
            vec![],
            r(&[src(), dst(), w()]),
        ),
        call(
            18,
            "gds.shortestPath.astar.stream",
            vec![],
            r(&[
                src(),
                dst(),
                ("latitudeProperty", txt("lat")),
                ("longitudeProperty", txt("lng")),
                w(),
            ]),
        ),
        call(19, "gds.bellmanFord.stream", vec![], r(&[src(), w()])),
        call(
            20,
            "gds.findNegativeCycle.stream",
            vec![],
            r(&[src(), ("relationshipWeightProperty", txt("neg"))]),
        ),
        call(21, "gds.spfa.stream", vec![], r(&[src(), w()])),
        call(
            23,
            "gds.allShortestPaths.delta.stream",
            vec![],
            r(&[src(), w()]),
        ),
        call(24, "gds.johnson.stream", vec![], r(&[w()])),
        call(25, "gds.floydWarshall.stream", vec![], r(&[w()])),
        call(26, "gds.seidel.stream", vec![], r(&[])),
        call(27, "gds.allShortestPaths.stream", vec![], r(&[w()])),
        call(
            28,
            "gds.allShortestPathsBetweenNodes.stream",
            vec![],
            r(&[src(), dst()]),
        ),
        call(
            29,
            "gds.shortestPath.yens.stream",
            vec![],
            r(&[src(), dst(), ("k", int(3)), w()]),
        ),
        call(
            30,
            "gds.kShortestPath.stream",
            vec![],
            r(&[src(), ("k", int(2)), w()]),
        ),
        call(
            31,
            "algo.all_simple_paths",
            vec![g.n(0), g.n(9), strs(&[]), int(4)],
            r(&[]),
        ),
        call(32, "gds.dag.longestPath.stream", vec![], r(&[dag(), w()])),
        call(34, "gds.degree.stream", vec![], r(&[])),
        call(35, "gds.betweenness.stream", vec![], r(&[])),
        call(38, "gds.closeness.stream", vec![], r(&[])),
        call(39, "gds.closeness.harmonic.stream", vec![], r(&[])),
        call(40, "gds.eigenvector.stream", vec![], r(&[])),
        call(
            41,
            "katz_centrality.get",
            vec![Value::Float(0.2), Value::Float(0.01)],
            r(&[]),
        ),
        call(42, "gds.pageRank.stream", vec![], r(&[w()])),
        call(
            43,
            "gds.pageRank.stream",
            vec![],
            r(&[("sourceNodes", g.nodes(&[0, 5]))]),
        ),
        call(44, "gds.articleRank.stream", vec![], r(&[])),
        call(45, "gds.hits.stream", vec![], r(&[])),
        call(
            59,
            "gds.influenceMaximization.celf.stream",
            vec![],
            r(&[("seedSetSize", int(2)), seed()]),
        ),
        call(61, "gds.louvain.stream", vec![], r(&[])),
        call(62, "gds.leiden.stream", vec![], r(&[seed()])),
        call(63, "gds.labelPropagation.stream", vec![], r(&[])),
        call(
            64,
            "gds.sllpa.stream",
            vec![],
            r(&[("maxIterations", int(4)), seed()]),
        ),
        call(65, "gds.modularityOptimization.stream", vec![], r(&[])),
        call(76, "cugraph.spectral_clustering.get", vec![int(2)], r(&[])),
        call(
            77,
            "cugraph.balanced_cut_clustering.get",
            vec![int(2)],
            r(&[]),
        ),
        call(78, "gds.maxkcut.stream", vec![], r(&[seed()])),
        call(
            80,
            "gds.kmeans.stream",
            vec![],
            r(&[("nodeProperty", txt("vec")), ("k", int(2)), seed()]),
        ),
        call(
            81,
            "gds.hdbscan.stream",
            vec![],
            r(&[
                ("nodeProperty", txt("vec")),
                ("samples", int(2)),
                ("minClusterSize", int(2)),
            ]),
        ),
        call(
            82,
            "gds.modularity.stream",
            vec![],
            r(&[("communityProperty", txt("c"))]),
        ),
        call(
            82,
            "gds.conductance.stream",
            vec![],
            r(&[("communityProperty", txt("c"))]),
        ),
        call(83, "gds.wcc.stream", vec![], r(&[])),
        call(84, "gds.connectedComponents.stream", vec![], r(&[])),
        call(85, "gds.scc.stream", vec![], r(&[])),
        call(86, "gds.condensation.stream", vec![], r(&[])),
        call(89, "biconnected_components.get", vec![], r(&[])),
        call(90, "gds.articulationPoints.stream", vec![], r(&[])),
        call(91, "gds.bridges.stream", vec![], r(&[])),
        call(93, "gds.kcore.stream", vec![], r(&[])),
        call(105, "gds.nodeSimilarity.stream", vec![], r(&[])),
        call(
            105,
            "gds.nodeSimilarity.filtered.stream",
            vec![],
            r(&[
                ("sourceNodeFilter", txt("A")),
                ("targetNodeFilter", txt("B")),
            ]),
        ),
        call(
            106,
            "gds.knn.stream",
            vec![],
            r(&[("nodeProperties", txt("vec")), ("topK", int(2)), seed()]),
        ),
        call(
            106,
            "gds.knn.filtered.stream",
            vec![],
            r(&[
                ("nodeProperties", txt("vec")),
                ("topK", int(2)),
                seed(),
                ("sourceNodeFilter", txt("A")),
                ("targetNodeFilter", txt("B")),
            ]),
        ),
        call(120, "gds.triangleCount.stream", vec![], r(&[])),
        call(120, "gds.triangles", vec![], r(&[])),
        call(121, "gds.localClusteringCoefficient.stream", vec![], r(&[])),
        call(123, "gds.eccentricity.stream", vec![], r(&[])),
        call(128, "gds.girth.stream", vec![], r(&[])),
        call(143, "gds.laplacianMatrix.stream", vec![], r(&[w()])),
        call(147, "gds.spanningTree.stream", vec![], r(&[src(), w()])),
        call(
            149,
            "gds.kSpanningTree.write",
            vec![],
            r(&[src(), ("k", int(4)), ("writeProperty", txt("exit")), w()]),
        ),
        call(
            151,
            "gds.countSpanningTrees.stream",
            vec![],
            r(&[("orientation", txt("UNDIRECTED"))]),
        ),
        call(
            153,
            "gds.steinerTree.stream",
            vec![],
            r(&[src(), ("targetNodes", g.nodes(&[6, 9])), w()]),
        ),
        call(
            154,
            "gds.prizeSteinerTree.stream",
            vec![],
            r(&[("prizeProperty", txt("p")), w()]),
        ),
        call(
            155,
            "gds.maxFlow.stream",
            vec![],
            r(&[
                ("sourceNodes", g.nodes(&[0])),
                ("targetNodes", g.nodes(&[9])),
                ("capacityProperty", txt("capacity")),
            ]),
        ),
        call(
            157,
            "gds.maxFlow.minCost.stream",
            vec![],
            r(&[
                ("sourceNodes", g.nodes(&[0])),
                ("targetNodes", g.nodes(&[9])),
                ("capacityProperty", txt("capacity")),
            ]),
        ),
        call(161, "gds.maximumMatching.stream", vec![], r(&[])),
        call(163, "bipartite_matching.max", vec![], r(&[])),
        call(169, "gds.maximalCliques.stream", vec![], r(&[])),
        call(171, "gds.cliqueCounting.stream", vec![], r(&[])),
        call(173, "graph_coloring.color_graph", vec![], r(&[])),
        call(174, "gds.dsaturColoring.stream", vec![], r(&[])),
        call(176, "gds.k1coloring.stream", vec![], r(&[])),
        call(177, "gds.greedyFeedbackArcSet.stream", vec![], r(&[])),
        call(
            178,
            "set_cover.greedy",
            vec![g.nodes(&[0, 1, 2, 1, 3]), g.nodes(&[5, 5, 6, 7, 7])],
            r(&[]),
        ),
        call(180, "cycles.get", vec![], r(&[])),
        call(181, "gds.elementaryCircuits.stream", vec![], r(&[])),
        call(
            187,
            "tsp.solve",
            vec![g.nodes(&[0, 1, 2, 3, 4, 5, 6, 7])],
            r(&[]),
        ),
        call(188, "vrp.route", vec![g.n(0), int(2)], r(&[])),
        call(
            189,
            "gds.isIsomorphic.stream",
            vec![],
            r(&[
                ("otherNodeLabels", txt("G")),
                ("otherRelationshipTypes", strs(&["D", "C"])),
            ]),
        ),
        call(
            190,
            "gds.isIsomorphicSubgraph.stream",
            vec![],
            r(&[
                ("otherNodeLabels", txt("A")),
                ("otherRelationshipTypes", txt("D")),
            ]),
        ),
        call(
            194,
            "gds.isBipartiteUndirected.stream",
            vec![],
            r(&[("relationshipTypes", txt("C"))]),
        ),
        call(203, "gds.isTournament.stream", vec![], r(&[])),
        call(
            204,
            "gds.isDegreeSequenceGraphlike.stream",
            vec![],
            r(&[(
                "degreeSequence",
                Value::List(vec![int(2), int(2), int(2)].into()),
            )]),
        ),
        call(205, "gds.transitiveClosure.stream", vec![], r(&[dag()])),
        call(206, "gds.transitiveReduction.stream", vec![], r(&[dag()])),
    ];
    for f in [
        "gds.similarity.cosine",
        "gds.similarity.pearson",
        "gds.similarity.euclideanDistance",
        "gds.similarity.euclidean",
        "gds.similarity.jaccard",
        "gds.similarity.overlap",
    ] {
        t.push(call(107, f, vec![v1.clone(), v2.clone()], None));
    }
    t.push(pair("gds.linkprediction.adamicAdar", 112));
    t.push(pair("gds.linkprediction.commonNeighbors", 113));
    t.push(pair("gds.linkprediction.preferentialAttachment", 114));
    t.push(pair("gds.linkprediction.resourceAllocation", 115));
    t.push(call(
        116,
        "gds.linkprediction.sameCommunity",
        vec![g.n(0), g.n(3), txt("c")],
        None,
    ));
    t.push(pair("gds.linkprediction.totalNeighbors", 117));
    t
}

/// rmp #70: the exit conditions 1 to 5 of Sprint 5 for all 97 entries
/// (module documentation).
#[test]
fn all_97_entries_meet_the_exit_conditions() {
    current(async {
        let g = Graph::new().await;
        let table = table(&g);

        // Registration: the table names exactly the registered algorithm
        // routines (stream modes, the write-only ALG-149, the functions),
        // and covers the inventory.
        let mut registered: BTreeSet<&str> = super::ENTRIES
            .iter()
            .map(|e| {
                if e.stream.is_empty() {
                    e.write.unwrap()
                } else {
                    e.stream
                }
            })
            .collect();
        for r in super::functions::routines() {
            registered.insert(
                table
                    .iter()
                    .find(|c| c.proc == r.sig.name)
                    .unwrap_or_else(|| panic!("{} is not in the table", r.sig.name))
                    .proc,
            );
        }
        let named: BTreeSet<&str> = table.iter().map(|c| c.proc).collect();
        assert_eq!(named, registered, "the table names every routine once");
        let reg = crate::proc::Registry::with_builtins();
        for c in &table {
            assert!(reg.get(c.proc).is_some(), "{} is registered", c.proc);
        }
        let covered: BTreeSet<u16> = table.iter().map(|c| c.alg).collect();
        assert_eq!(covered, INVENTORY.iter().copied().collect());
        let by_entries: BTreeSet<u16> = super::ENTRIES
            .iter()
            .flat_map(|e| e.algs.iter().copied())
            .chain([107, 112, 113, 114, 115, 116, 117])
            .collect();
        assert_eq!(by_entries, covered, "the entries serve the inventory");

        let mut parallel_seen = BTreeSet::new();
        for call in &table {
            let entry = super::ENTRIES.iter().find(|e| {
                e.stream == call.proc || (e.stream.is_empty() && e.write == Some(call.proc))
            });
            let parallel = PARALLEL.contains(&call.alg);
            // Classification against `algorithm-entries.md`.
            if let Some(e) = entry {
                assert_eq!(
                    e.parallel, parallel,
                    "ALG-{:03} {}: classification",
                    call.alg, call.proc
                );
                assert!(e.algs.contains(&call.alg), "{}", call.proc);
            } else {
                assert!(!parallel, "{} is a function", call.proc);
            }
            if parallel {
                parallel_seen.insert(call.alg);
            }

            // Determinism and workers: bit-equal at 1 to 16, twice each.
            let conc = call.config.as_ref().map(|_| 1);
            let trace = super::trace::Recording::start();
            let (first, w1) = g.run(call, conc).await;
            let events = trace.take();
            drop(trace);
            // The blocks of the widest call of the scheduler: the nodes, and
            // for ALG-029 the spur positions of a round, one search each.
            let blocks = if call.alg == 29 {
                let spurs = events.iter().filter_map(|e| {
                    let (from, to) = e
                        .strip_prefix("round: ")?
                        .rsplit_once(' ')?
                        .1
                        .split_once("..")?;
                    Some(to.parse::<usize>().unwrap() - from.parse::<usize>().unwrap())
                });
                spurs.max().expect("the rounds of ALG-029")
            } else {
                NODES
            };
            let mut workers = vec![w1];
            for c in 1..=16usize {
                for rep in 1..=2 {
                    let (rows, w) = g.run(call, call.config.as_ref().map(|_| c)).await;
                    if let Some((row, detail)) = first_difference(&first, &rows) {
                        panic!(
                            "ALG-{:03} {}: concurrency {c}, run {rep}, row {row}: {detail}",
                            call.alg, call.proc
                        );
                    }
                    if parallel {
                        assert!(
                            w == crate::workers::cap(c).min(blocks),
                            "ALG-{:03} {}: {w} workers at concurrency {c}",
                            call.alg,
                            call.proc
                        );
                    } else {
                        assert_eq!(
                            w, 1,
                            "ALG-{:03} {}: {w} workers at concurrency {c}",
                            call.alg, call.proc
                        );
                    }
                    if rep == 1 {
                        workers.push(w);
                    }
                }
            }

            // CALL and the Rust API on one snapshot.
            let tx = g.s.begin(TransactionOptions::default()).await.unwrap();
            let by_call = g
                .rows_in(&tx, call, call.config.as_ref(), false)
                .await
                .unwrap();
            let by_api = g
                .rows_in(&tx, call, call.config.as_ref(), true)
                .await
                .unwrap();
            tx.rollback().await.unwrap();
            assert_eq!(
                first_difference(&by_call, &by_api),
                None,
                "ALG-{:03} {}: CALL and the Rust API",
                call.alg,
                call.proc
            );
            assert_eq!(first_difference(&first, &by_call), None, "{}", call.proc);

            // The memory cap: a 4 KiB transaction limit.
            let over = if call.config.is_some() {
                let mut limits = g.s.limits();
                limits.memory = Some(LIMIT);
                g.s.set_limits(limits);
                let tx = g.s.begin(TransactionOptions::default()).await.unwrap();
                let plain = drain(
                    tx.execute("MATCH (n) RETURN n.uid AS u", Parameters::new())
                        .await
                        .unwrap(),
                )
                .await
                .expect("a plain statement stays within the limit");
                assert_eq!(plain.len(), NODES);
                let e = match g.rows_in(&tx, call, call.config.as_ref(), false).await {
                    Err(e) => e,
                    Ok(r) => panic!(
                        "ALG-{:03} {}: {} rows under a {LIMIT} B limit",
                        call.alg,
                        call.proc,
                        r.len()
                    ),
                };
                assert_eq!(e.code(), "51N73", "ALG-{:03} {}: {e}", call.alg, call.proc);
                let after = tx
                    .execute("MATCH (n) RETURN n", Parameters::new())
                    .await
                    .unwrap_err();
                assert_eq!(
                    after.code(),
                    "25N05",
                    "{}: the transaction is aborted",
                    call.proc
                );
                let _ = tx.rollback().await;
                limits.memory = None;
                g.s.set_limits(limits);
                "51N73, 25N05"
            } else {
                "function: no projection"
            };
            eprintln!(
                "EXIT ALG-{:03} {}: {} rows; parallel {parallel}; workers at concurrency 1..16 {:?}; CALL = API; over the limit: {over}",
                call.alg,
                call.proc,
                first.len(),
                &workers[1..]
            );
        }
        assert_eq!(parallel_seen, PARALLEL.iter().copied().collect());
        let engine = g.db.engine_handle();
        let acc = engine.accountant();
        assert!(acc.peak() <= acc.cap(), "accountant peak within the cap");
        eprintln!(
            "EXIT accountant peak {} B, cap {} B; {} routines, {} entries",
            acc.peak(),
            acc.cap(),
            table.len(),
            covered.len()
        );
        g.db.close().await.unwrap();
    });
}

/// rmp #70: the rounds of the parallel entries whose count no earlier
/// task compared with the reference, on the reference's graphs.
///
/// * ALG-176: lpg's Jones-Plassmann rounds (the `round` events of the
///   trace) against GDS 2026.09.0's `ranIterations` (`*.gds.k1.stats`,
///   rmp #68). GDS counts speculative colouring and validation passes, a
///   different quantity; both are recorded.
/// * ALG-106: `ranIterations` and `didConverge` of `gds.knn.write`
///   against `gds.knn.stats` at `concurrency` 1 with the same seed
///   (`oracle-cases/gds_cases_70.sh`). lpg's sampling is not GDS's
///   (parity entry, TS-25), so equal counts are not expected.
///
/// The measured values are pinned, so a change of round count fails.
#[test]
fn rounds_against_the_references() {
    use super::tests_paths::Lab;
    use crate::test_support::algo::expected;
    current(async {
        // Measured on 2026-10-12 (rmp #70).
        let k1 = [
            ("karate", 6usize),
            ("zipf60", 9),
            ("uniform60", 13),
            ("zipf300", 24),
        ];
        for (f, pinned) in k1 {
            let l = Lab::load(f).await;
            let rec = super::trace::Recording::start();
            let rows = l.once("gds.k1coloring.stream", &[], record(&[])).await;
            let rounds = super::trace::only(&rec.take(), &["round"]).len();
            drop(rec);
            let gds = &expected(&format!("{f}.gds.k1.stats.jsonl"))[0];
            eprintln!(
                "LAB rounds 176 {f}: lpg {rounds} Jones-Plassmann rounds, {} rows; GDS ranIterations {}, colorCount {}",
                rows.len(),
                gds["ranIterations"],
                gds["colorCount"]
            );
            assert_eq!(rounds, pinned, "ALG-176 rounds on {f}");
            l.f.db.close().await.unwrap();
        }
        for (f, pinned) in [("zipf60", 7), ("uniform60", 6)] {
            let l = Lab::load(f).await;
            let tx = l.f.s.begin(TransactionOptions::default()).await.unwrap();
            let (text, ps) = call_text(
                "gds.knn.write",
                &[],
                &record(&[
                    ("nodeProperties", txt("vec")),
                    ("topK", int(5)),
                    ("randomSeed", int(42)),
                    ("writeRelationshipType", txt("SIM")),
                    ("writeProperty", txt("score")),
                ]),
            );
            let row = drain(tx.execute(&text, ps).await.unwrap())
                .await
                .unwrap()
                .remove(0);
            tx.rollback().await.unwrap();
            let cols = super::similarity::KNN.write_columns;
            let at = |c: &str| row[cols.iter().position(|x| *x == c).unwrap()].clone();
            let gds = &expected(&format!("{f}.gds.knn.stats.jsonl"))[0];
            eprintln!(
                "LAB rounds 106 {f}: lpg ranIterations {:?}, didConverge {:?}; GDS ranIterations {}, didConverge {}",
                at("ranIterations"),
                at("didConverge"),
                gds["ranIterations"],
                gds["didConverge"]
            );
            assert_eq!(
                (at("ranIterations"), at("didConverge")),
                (int(pinned), Value::Bool(true)),
                "ALG-106 rounds on {f}"
            );
            l.f.db.close().await.unwrap();
        }
    });
}

/// The FR-ALG-001 table of the crate documentation (`Session::run_algorithm`)
/// as the registry gives it: one row per inventory entry with its name
/// (`algorithm-entries.md`) and its routines.
fn documented_table() -> Vec<String> {
    let names = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("docs/technical-spec/algorithm-entries.md"),
    )
    .expect("algorithm-entries.md");
    let mut out = Vec::new();
    for alg in INVENTORY {
        let name = names
            .lines()
            .find_map(|l| {
                let cells: Vec<&str> = l.split('|').map(str::trim).collect();
                (cells.len() > 3 && cells[1] == format!("{alg:03}")).then(|| cells[2].to_string())
            })
            .unwrap_or_else(|| panic!("ALG-{alg:03} in algorithm-entries.md"));
        let mut procs: Vec<String> = Vec::new();
        for e in super::ENTRIES.iter().filter(|e| e.algs.contains(&alg)) {
            if !e.stream.is_empty() {
                procs.push(e.stream.to_string());
            }
            procs.extend(e.write.map(str::to_string));
        }
        for r in super::functions::routines() {
            let n = r.sig.name.as_str();
            let of = match n {
                _ if n.starts_with("gds.similarity.") => 107,
                "gds.linkprediction.adamicAdar" => 112,
                "gds.linkprediction.commonNeighbors" => 113,
                "gds.linkprediction.preferentialAttachment" => 114,
                "gds.linkprediction.resourceAllocation" => 115,
                "gds.linkprediction.sameCommunity" => 116,
                "gds.linkprediction.totalNeighbors" => 117,
                other => panic!("an unknown function {other}"),
            };
            if of == alg {
                procs.push(n.to_string());
            }
        }
        let parallel = if PARALLEL.contains(&alg) { "yes" } else { "no" };
        let procs: Vec<String> = procs.iter().map(|p| format!("`{p}`")).collect();
        out.push(format!(
            "| {alg:03} | {name} | {parallel} | {} |",
            procs.join(", ")
        ));
    }
    out
}

/// The crate documentation lists every provided entry with its routines
/// (FR-ALG-001), as the registry has them.
#[test]
fn the_documented_entries_are_the_registered_ones() {
    let want = documented_table();
    let text = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/api/session.rs"),
    )
    .expect("session.rs");
    let got: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter_map(|l| l.strip_prefix("/// "))
        .filter(|l| l.starts_with("| ") && l.as_bytes().get(2).is_some_and(u8::is_ascii_digit))
        .map(str::to_string)
        .collect();
    if got != want {
        panic!(
            "the FR-ALG-001 table of `Session::run_algorithm` differs from the registry; expected:\n{}",
            want.join("\n")
        );
    }
}

/// Entries also run with `orientation` `REVERSE` and `UNDIRECTED` by
/// [`every_entry_gives_the_recorded_rows_on_random_graphs`]: the entries
/// the disk projection rewrote (rmp #94, design §5.6 B\*) and a sample of
/// class B.
const ORIENTED: [u16; 24] = [
    4, 11, 24, 27, 29, 35, 42, 61, 62, 63, 64, 65, 78, 83, 85, 86, 90, 91, 120, 121, 163, 169, 171,
    203,
];

/// A seeded random multigraph of the exit graph's schema: `n` nodes,
/// `m` edges of types `D` and `C` between random ends, with parallel
/// edges and self-loops; weights from a small set, so that ties occur;
/// `neg` negative on about one edge in eight.
async fn random_graph(seed: u64, n: usize, m: usize) -> Graph {
    use rand::{Rng, SeedableRng};
    let mut r = rand::rngs::ChaCha8Rng::seed_from_u64(seed);
    let mut edges: Vec<(usize, usize, &str, f64)> = Vec::new();
    while edges.len() < m {
        let a = (r.next_u64() % n as u64) as usize;
        let roll = r.next_u64() % 16;
        let b = match roll {
            0 => a,
            1 if !edges.is_empty() => edges[(r.next_u64() % edges.len() as u64) as usize].1,
            _ => (r.next_u64() % n as u64) as usize,
        };
        let t = if r.next_u64() % 4 == 0 { "C" } else { "D" };
        let w = [0.5, 1.0, 1.5, 2.0, 2.25, 3.0][(r.next_u64() % 6) as usize];
        edges.push((a, b, t, w));
        if roll == 2 {
            // A parallel edge.
            edges.push((a, b, t, w + 1.0));
        }
    }
    let flip = r.next_u64() as usize;
    Graph::with_edges(&edges, n, move |a, b, w| {
        if (a * 31 + b).wrapping_add(flip) % 8 == 0 {
            -w
        } else {
            w
        }
    })
    .await
}

/// rmp #94: every entry of the exit table gives the rows the in-memory
/// projection gave (commit `57c9f23`), bit for bit and in the same order,
/// on three seeded random multigraphs, and the rewritten entries also
/// under `REVERSE` and `UNDIRECTED` ([`super::oracle`]: the stream runs
/// are checked by `invoke`; the functions' rows here).
#[test]
fn every_entry_gives_the_recorded_rows_on_random_graphs() {
    current(async {
        for seed in [1u64, 2, 3] {
            let g = random_graph(seed, 16, 34).await;
            for call in table(&g) {
                if call.proc.ends_with(".write") {
                    continue;
                }
                let mut configs = vec![call.config.clone()];
                if ORIENTED.contains(&call.alg)
                    && let Some(c) = &call.config
                {
                    for o in ["REVERSE", "UNDIRECTED"] {
                        configs.push(Some(crate::test_support::algo::with(
                            c,
                            "orientation",
                            txt(o),
                        )));
                    }
                }
                for config in configs {
                    let (text, ps) = text_of(&call, config.as_ref());
                    let tx = g.s.begin(TransactionOptions::default()).await.unwrap();
                    let out = match tx.execute(&text, ps).await {
                        Ok(stream) => drain(stream).await,
                        Err(e) => Err(e),
                    };
                    let _ = tx.rollback().await;
                    if config.is_none() {
                        let key = super::oracle::key(
                            call.proc,
                            &record(&[("seed", int(seed as i64))]),
                            &call.args,
                            0,
                        );
                        super::oracle::dump(
                            call.proc,
                            key,
                            &record(&[]),
                            &call.args,
                            out.as_deref(),
                        );
                        match &out {
                            Ok(rows) => super::oracle::check(call.proc, key, Ok(rows)),
                            Err(e) => super::oracle::check(call.proc, key, Err(e.code())),
                        }
                    }
                }
            }
        }
    });
}

/// rmp #416, #418: every routine with each of its integer settings, and
/// each integer argument, at the largest INTEGER, 2^62 and 10^18. A run
/// ends with rows or with a refusal: never with an internal error, which a
/// panic becomes, nor past its reservation, which `mem_check` asserts in
/// every run. The time limit ends the runs that only repeat a round.
#[test]
fn every_integer_setting_is_bounded_at_its_extremes() {
    use super::config::{COMMON, Ty};
    const REFUSALS: [&str; 6] = ["22N11", "22G03", "22003", "25N14", "51N72", "51N73"];
    current(async {
        let g = Graph::new().await;
        let mut wrong = Vec::new();
        let mut calls = 0;
        for call in table(&g) {
            let entry = super::ENTRIES
                .iter()
                .find(|e| e.stream == call.proc || e.write == Some(call.proc));
            let keys: Vec<&str> = COMMON
                .iter()
                .chain(entry.map_or(&[][..], |e| e.keys))
                .filter(|k| matches!(k.ty, Ty::Int { .. }))
                .map(|k| k.name)
                .collect();
            for x in [i64::MAX, 1 << 62, 1_000_000_000_000_000_000] {
                let mut cases: Vec<(String, Call)> = Vec::new();
                if let (Some(c), Some(_)) = (&call.config, entry) {
                    for k in &keys {
                        let mut one = call.clone();
                        one.config = Some(crate::test_support::algo::with(c, k, int(x)));
                        cases.push(((*k).to_string(), one));
                    }
                }
                for (i, a) in call.args.iter().enumerate() {
                    if matches!(a, Value::Int(_)) {
                        let mut one = call.clone();
                        one.args[i] = int(x);
                        cases.push((format!("argument {i}"), one));
                    }
                }
                for (what, one) in cases {
                    calls += 1;
                    let (text, ps) = text_of(&one, one.config.as_ref());
                    let tx =
                        g.s.begin(TransactionOptions {
                            limits: Some(crate::Limits {
                                time: Some(std::time::Duration::from_millis(200)),
                                memory: Some(16 << 20),
                                ..crate::Limits::default()
                            }),
                            ..TransactionOptions::default()
                        })
                        .await
                        .unwrap();
                    let out = match tx.execute(&text, ps).await {
                        Ok(stream) => drain(stream).await,
                        Err(e) => Err(e),
                    };
                    let _ = tx.rollback().await;
                    if let Err(e) = out
                        && !REFUSALS.contains(&e.code())
                    {
                        wrong.push(format!("{} {what} = {x}: {e}", one.proc));
                    }
                }
            }
        }
        assert!(calls > 300, "{calls} calls");
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    });
}

/// Entries whose time grows exponentially on a random graph, left out of
/// [`lab_c_alg`]: 031 all simple paths, 169 maximal cliques, 171 clique
/// counting, 180 cycles (every combination of up to 63 fundamental
/// cycles), 181 elementary circuits, 189 and 190 isomorphism.
const EXPONENTIAL: [u16; 7] = [31, 169, 171, 180, 181, 189, 190];

/// Laboratory record (rmp #95): `c_alg`, the heap bytes per node that each
/// entry's run adds, measured by the allocation counter of the memory
/// check (`algo::mem_check`) on two seeded random graphs of the exit
/// graph's schema, `n` = 250 and 1 000 with `m = n` (sparse, so that the
/// exponential outputs stay small): `c_alg = (heap(1000) − heap(250)) /
/// 750`, which cancels the fixed buffers; the reservation per node at
/// `n` = 1 000 is printed beside it. Prints a Markdown table.
#[test]
#[ignore = "laboratory measurement"]
fn lab_c_alg() {
    use super::mem_check::{Figures, RECORD};
    current(async {
        let mut by_size: Vec<std::collections::BTreeMap<String, Figures>> = Vec::new();
        for n in [250usize, 1000] {
            let g = random_graph(21, n, n).await;
            let mut got = std::collections::BTreeMap::new();
            for call in table(&g) {
                if call.proc.ends_with(".write")
                    || call.config.is_none()
                    || EXPONENTIAL.contains(&call.alg)
                {
                    continue;
                }
                *RECORD.lock().unwrap() = Some(Vec::new());
                let (text, ps) = text_of(&call, call.config.as_ref());
                let tx = g.s.begin(TransactionOptions::default()).await.unwrap();
                let out = match tx.execute(&text, ps).await {
                    Ok(stream) => drain(stream).await,
                    Err(e) => Err(e),
                };
                if let Err(e) = &out {
                    eprintln!(
                        "not measured: {:03} {} at n = {n}: {e}",
                        call.alg, call.proc
                    );
                }
                let ok = out.is_ok();
                let _ = tx.rollback().await;
                let runs = RECORD.lock().unwrap().take().unwrap_or_default();
                if ok && let Some(f) = runs.into_iter().last() {
                    got.insert(format!("{:03} {}", call.alg, call.proc), f);
                }
            }
            by_size.push(got);
        }
        eprintln!("| ALG | Procedure | c_alg (B/node) | reserved / n at n = 1 000 (B/node) |");
        eprintln!("|---|---|---|---|");
        for (k, big) in &by_size[1] {
            let Some(small) = by_size[0].get(k) else {
                continue;
            };
            let dn = (big.n - small.n) as f64;
            let c = (big.heap as f64 - small.heap as f64) / dn;
            let (alg, proc) = k.split_once(' ').unwrap();
            eprintln!(
                "| {alg} | `{proc}` | {:.1} | {:.1} |",
                c.max(0.0),
                big.reserved as f64 / big.n as f64
            );
        }
    });
}

/// rmp #173 to #175: the calls whose heap outgrew their reservations on a
/// node of large degree (TEST 1426 on rmp #159) stay within them under the
/// memory check (`algo::mem_check`, which fails the run with 50N00):
/// ALG-004 `pathSubgraphAll`, 023, 030, 155, 157 and 174 of the table, at
/// `concurrency` 1 and 4, on the exit graph plus 20 000 edges, once from
/// node 10 to 1 000 leaves (a node of degree 20 000) and once between
/// random nodes.
#[test]
fn large_degree_calls_stay_within_their_reservations() {
    use rand::{RngExt, SeedableRng};
    const CHECKED: [(u16, &str); 6] = [
        (4, "gds.pathSubgraphAll.stream"),
        (23, "gds.allShortestPaths.delta.stream"),
        (30, "gds.kShortestPath.stream"),
        (155, "gds.maxFlow.stream"),
        (157, "gds.maxFlow.minCost.stream"),
        (174, "gds.dsaturColoring.stream"),
    ];
    current(async {
        let mut r = rand::rngs::ChaCha8Rng::seed_from_u64(159);
        let mut hub = EDGES.to_vec();
        hub.extend((0..20_000).map(|i| (10, 11 + i % 1000, "D", 1.0)));
        let mut spread = EDGES.to_vec();
        spread.extend((0..20_000).map(|_| {
            (
                11 + r.random_range(0..1000usize),
                11 + r.random_range(0..1000usize),
                "D",
                1.0,
            )
        }));
        let mut failures = Vec::new();
        for (name, edges) in [("hub", hub), ("spread", spread)] {
            let g = Graph::with_edges(&edges, 1011, |_, _, w| w).await;
            let mut ran = 0;
            for call in table(&g) {
                if !CHECKED.contains(&(call.alg, call.proc)) {
                    continue;
                }
                for c in [1, 4] {
                    let config = call
                        .config
                        .as_ref()
                        .map(|cfg| crate::test_support::algo::with(cfg, "concurrency", int(c)));
                    let tx = g.s.begin(TransactionOptions::default()).await.unwrap();
                    if let Err(e) = g.rows_in(&tx, &call, config.as_ref(), false).await {
                        failures.push(format!(
                            "{name} ALG-{:03} {} at {c}: {e}",
                            call.alg, call.proc
                        ));
                    }
                    let _ = tx.rollback().await;
                    ran += 1;
                }
            }
            assert_eq!(ran, 2 * CHECKED.len(), "{name}");
        }
        assert!(failures.is_empty(), "{failures:#?}");
    });
}

/// The host of the bench API's two steps (rmp #196): an application
/// procedure that projects the requested call once and computes on it
/// twice, or once if `once`, keeping the rows of each computation.
#[cfg(feature = "bench")]
#[derive(Default)]
struct TwoStep {
    request: std::sync::Mutex<Option<(&'static str, Parameters)>>,
    out: std::sync::Mutex<Vec<Vec<Vec<Value>>>>,
    once: bool,
}

#[cfg(feature = "bench")]
impl TwoStep {
    fn take(&self) -> (&'static str, Parameters) {
        self.request.lock().unwrap().take().expect("a request")
    }

    fn keep(&self, rows: crate::proc::Rows) -> Result<(), crate::error::Error> {
        let rows = rows.collect::<Result<Vec<_>, _>>()?;
        self.out.lock().unwrap().push(rows);
        Ok(())
    }
}

#[cfg(feature = "bench")]
impl crate::proc::ReadProcedure for TwoStep {
    fn call(
        &self,
        cx: &mut crate::proc::ReadContext<'_>,
        _: &[Value],
    ) -> Result<crate::proc::Rows, crate::error::Error> {
        let (proc, params) = self.take();
        let mut p = crate::bench::algo::project(cx, proc, params)?;
        assert!(p.phase().is_some());
        for _ in 0..if self.once { 1 } else { 2 } {
            let (rows, _) = crate::bench::algo::compute(cx, &mut p)?;
            self.keep(rows)?;
        }
        Ok(Box::new(std::iter::empty()))
    }
}

#[cfg(feature = "bench")]
impl crate::proc::WriteProcedure for TwoStep {
    fn call(
        &self,
        cx: &mut crate::proc::WriteContext<'_>,
        _: &[Value],
    ) -> Result<crate::proc::Rows, crate::error::Error> {
        let (proc, params) = self.take();
        let mut p = crate::bench::algo::project(&mut cx.read, proc, params)?;
        for _ in 0..if self.once { 1 } else { 2 } {
            let (rows, _) = crate::bench::algo::compute_write(cx, &mut p)?;
            self.keep(rows)?;
        }
        Ok(Box::new(std::iter::empty()))
    }
}

/// rmp #196 AC 1: for every algorithm entry of the exit table, stream and
/// write modes, the bench API's two steps (one projection, then two
/// compute steps on it) return the rows `CALL` returns on the same
/// snapshot, write-mode times and the configuration aside, and leave the
/// same written values. Needs `--features bench`.
#[cfg(feature = "bench")]
#[test]
fn the_two_step_path_returns_the_rows_of_call_for_every_entry() {
    current(async {
        let g = Graph::new().await;
        let host = Arc::new(TwoStep::default());
        g.db.register_procedure(
            crate::proc::Signature::new("test.two_step_read", vec![], &[]),
            host.clone(),
        )
        .unwrap();
        g.db.register_write_procedure(
            crate::proc::Signature::new("test.two_step_write", vec![], &[]),
            host.clone(),
        )
        .unwrap();
        let reg = crate::proc::Registry::with_builtins();
        let mut checked = 0;
        for call in table(&g).iter().filter(|c| c.config.is_some()) {
            let tx = g.s.begin(TransactionOptions::default()).await.unwrap();
            let by_call = g
                .rows_in(&tx, call, call.config.as_ref(), false)
                .await
                .unwrap();
            tx.rollback().await.unwrap();

            let names = reg
                .get(call.proc)
                .expect("registered")
                .get()
                .sig
                .params
                .clone();
            let mut ps = Parameters::new();
            for (p, a) in names.iter().zip(&call.args) {
                ps.insert(p.name.clone(), a.clone());
            }
            ps.insert(
                "configuration".to_string(),
                call.config.clone().expect("a configuration"),
            );
            *host.request.lock().unwrap() = Some((call.proc, ps));
            host.out.lock().unwrap().clear();
            let write = call.proc.ends_with(".write");
            let tx = g.s.begin(TransactionOptions::default()).await.unwrap();
            let host_call = if write {
                "CALL test.two_step_write()"
            } else {
                "CALL test.two_step_read()"
            };
            drain(tx.execute(host_call, Parameters::new()).await.unwrap())
                .await
                .unwrap_or_else(|e| panic!("ALG-{:03} {}: {e}", call.alg, call.proc));
            let mut after = Vec::new();
            if write {
                after = drain(
                    tx.execute(
                        "MATCH (n) RETURN n.uid AS u, n.exit AS x ORDER BY u",
                        Parameters::new(),
                    )
                    .await
                    .unwrap(),
                )
                .await
                .unwrap();
            }
            tx.rollback().await.unwrap();
            let outs = std::mem::take(&mut *host.out.lock().unwrap());
            assert_eq!(outs.len(), 2, "{}", call.proc);
            for (i, mut rows) in outs.into_iter().enumerate() {
                if write {
                    let columns = super::ENTRIES
                        .iter()
                        .find(|e| e.write == Some(call.proc))
                        .expect("a write entry")
                        .write_columns;
                    for r in &mut rows {
                        *r = r
                            .iter()
                            .zip(columns)
                            .filter(|(_, c)| !c.ends_with("Millis") && **c != "configuration")
                            .map(|(v, _)| v.clone())
                            .collect();
                    }
                    rows.extend(after.iter().cloned());
                }
                assert_eq!(
                    first_difference(&by_call, &rows),
                    None,
                    "ALG-{:03} {}: compute step {}",
                    call.alg,
                    call.proc,
                    i + 1
                );
            }
            checked += 1;
        }
        assert!(checked > 90, "{checked} calls");
    });
}

/// The pool's counts: hits, misses, same-statement re-reads.
#[cfg(feature = "bench")]
type Counts = (u64, u64, u64);

/// A compute step of the bench API on a context `C`.
#[cfg(feature = "bench")]
type ComputeStep<C> =
    fn(
        &mut C,
        &mut crate::bench::algo::Projection,
    ) -> Result<(crate::proc::Rows, crate::bench::algo::Phase), crate::error::Error>;

/// The host of the bench API's steps for the reuse accounting check (rmp
/// #197): an application procedure that runs the requested number of
/// projections of the requested call, each followed by the requested
/// number of compute steps, and logs, before the first step and after
/// each step, the calling thread's statement mark and the pool's counts.
#[cfg(feature = "bench")]
#[derive(Default)]
struct Steps {
    /// The routine, its parameters, the projections, the computes on each.
    request: std::sync::Mutex<Option<(&'static str, Parameters, usize, usize)>>,
    log: std::sync::Mutex<Vec<(u64, Counts)>>,
}

#[cfg(feature = "bench")]
impl Steps {
    /// The request's steps, `compute` running each compute step.
    fn run<'a, C>(
        &self,
        cx: &mut C,
        read: fn(&mut C) -> &mut crate::proc::ReadContext<'a>,
        compute: ComputeStep<C>,
    ) -> Result<crate::proc::Rows, crate::error::Error> {
        let (proc, params, projections, computes) =
            self.request.lock().unwrap().take().expect("a request");
        let mark = |cx: &mut C| {
            let cx = read(cx);
            (
                crate::storage::counters::statement(),
                cx.tx.engine().pool().reuse_counts(),
            )
        };
        let mut log = vec![mark(cx)];
        for _ in 0..projections {
            let mut p = crate::bench::algo::project(read(cx), proc, params.clone())?;
            log.push(mark(cx));
            for _ in 0..computes {
                let (rows, _) = compute(cx, &mut p)?;
                rows.collect::<Result<Vec<_>, _>>()?;
                log.push(mark(cx));
            }
        }
        *self.log.lock().unwrap() = log;
        Ok(Box::new(std::iter::empty()))
    }
}

#[cfg(feature = "bench")]
impl crate::proc::ReadProcedure for Steps {
    fn call(
        &self,
        cx: &mut crate::proc::ReadContext<'_>,
        _: &[Value],
    ) -> Result<crate::proc::Rows, crate::error::Error> {
        self.run(cx, |cx| cx, crate::bench::algo::compute)
    }
}

#[cfg(feature = "bench")]
impl crate::proc::WriteProcedure for Steps {
    fn call(
        &self,
        cx: &mut crate::proc::WriteContext<'_>,
        _: &[Value],
    ) -> Result<crate::proc::Rows, crate::error::Error> {
        self.run(cx, |cx| &mut cx.read, crate::bench::algo::compute_write)
    }
}

/// rmp #197 (TS-08 Reuse accounting): the bench API's steps run under the
/// statement of the `CALL` that hosts them (the mark `Cursor::next_batch`
/// sets, adopted by the scheduler's workers), so their page hits are
/// accounted as those of the equivalent GQL `CALL`s. Each scenario runs on
/// a cold pool (the database reopened); the counts are printed
/// (`--nocapture`) for the task's log. The counts are those of the whole
/// pool, so the garbage collector is paused: every commit wakes it, a
/// read's too, and its page reads fell into the next statement (rmp #254).
#[cfg(feature = "bench")]
#[test]
fn bench_steps_account_page_hits_as_a_call_statement() {
    /// A host request: routine, parameters, projections, computes on each.
    type Request = (&'static str, Parameters, usize, usize);
    current(async {
        let g = Graph::new().await;
        g.db.close().await.unwrap();
        // Four workers: the projection's reads run on the scheduler's
        // workers, which adopt the caller's statement mark.
        let config = |write: bool| {
            let mut pairs = vec![
                ("relationshipWeightProperty", txt("weight")),
                ("concurrency", int(4)),
            ];
            if write {
                pairs.push(("writeProperty", txt("rank")));
            }
            record(&pairs)
        };
        let open = || async {
            let db = Database::open(
                g._dir.path(),
                no_flush(),
                32 << 20,
                Options::new(Arc::new(AllowAll)),
            )
            .await
            .expect("open");
            crate::tx::tests::pause_gc(&db.engine_handle());
            let s = db.session(OWNER, None, None).await.expect("session");
            let host = Arc::new(Steps::default());
            db.register_procedure(
                crate::proc::Signature::new("test.steps", vec![], &[]),
                host.clone(),
            )
            .unwrap();
            db.register_write_procedure(
                crate::proc::Signature::new("test.steps_write", vec![], &[]),
                host.clone(),
            )
            .unwrap();
            (db, s, host)
        };
        let delta = |a: Counts, b: Counts| (b.0 - a.0, b.1 - a.1, b.2 - a.2);
        // Runs `statements` (text, parameters, the host's request) on a
        // cold pool: each statement's counts and the host's log.
        let run = |statements: Vec<(String, Parameters, Option<Request>)>| {
            let open = &open;
            async move {
                let (db, s, host) = open().await;
                let counts = || db.engine_handle().pool().reuse_counts();
                let mut out = Vec::new();
                for (text, ps, request) in statements {
                    *host.request.lock().unwrap() = request;
                    let before = counts();
                    rows(&s, &text, ps).await.expect("the statement");
                    let log = std::mem::take(&mut *host.log.lock().unwrap());
                    out.push((delta(before, counts()), log));
                }
                db.close().await.unwrap();
                out
            }
        };
        let routine = |write: bool| {
            if write {
                "gds.pageRank.write"
            } else {
                "gds.pageRank.stream"
            }
        };
        // One host call: `p` projections of the routine, `c` computes on each.
        let host = |write: bool, p: usize, c: usize| {
            let mut ps = Parameters::new();
            ps.insert("configuration".to_string(), config(write));
            let text = if write {
                "CALL test.steps_write()"
            } else {
                "CALL test.steps()"
            };
            (
                text.to_string(),
                Parameters::new(),
                Some((routine(write), ps, p, c)),
            )
        };
        // `k` `CALL`s of the routine in one statement, joined by `NEXT`. A
        // write-mode routine is called only as a statement of its own
        // (42N02 in a query), so once.
        let calls = |write: bool, k: usize| {
            let (text, ps) = call_text(routine(write), &[], &config(write));
            if write {
                assert_eq!(k, 1);
                return (text, ps, None);
            }
            let mut t = format!("{text} YIELD nodeId AS m1 RETURN count(m1) AS c1");
            for i in 2..=k {
                let prev: Vec<String> = (1..i).map(|j| format!("c{j}")).collect();
                t.push_str(&format!(
                    " NEXT {text} YIELD nodeId AS m{i} RETURN {}, count(m{i}) AS c{i}",
                    prev.join(", ")
                ));
            }
            (t, ps, None)
        };
        // Every step of a host call runs under one statement, not none.
        let one_mark = |log: &[(u64, Counts)]| {
            let id = log[0].0;
            assert_ne!(id, crate::storage::counters::NO_STATEMENT, "{log:?}");
            assert!(log.iter().all(|(s, _)| *s == id), "{log:?}");
            id
        };
        // The counts of each step of a host call.
        let steps = |log: &[(u64, Counts)]| -> Vec<Counts> {
            log.windows(2).map(|w| delta(w[0].1, w[1].1)).collect()
        };

        for write in [false, true] {
            // Several projections in one statement: each projection after
            // the first re-reads the pages the first loaded, and those hits
            // are same-statement re-reads, as those of a second `CALL` in
            // one statement are; the statements' re-reads are equal.
            // In write mode only the host can run several projections in one
            // statement.
            for k in 1..=3 {
                let by_call = if write && k > 1 {
                    Vec::new()
                } else {
                    run(vec![calls(write, k)]).await
                };
                let by_host = run(vec![host(write, k, 1)]).await;
                eprintln!("write {write}: {k} CALLs {by_call:?}; host {k} projections {by_host:?}");
                let ((_, _, host_rereads), ref log) = by_host[0];
                if let Some(((_, _, call_rereads), _)) = by_call.first() {
                    assert_eq!(*call_rereads, host_rereads, "write {write}, k {k}");
                }
                one_mark(log);
                // Steps: project, compute, project, compute, …
                for (i, (hits, misses, rereads)) in steps(log).into_iter().enumerate() {
                    if i >= 2 && i % 2 == 0 {
                        assert!(
                            hits > 0 && rereads == hits && misses == 0,
                            "write {write}, step {i}: {log:?}"
                        );
                    }
                }
                if k > 1 {
                    assert!(host_rereads > 0, "write {write}, k {k}");
                }
            }

            // Two computes on one projection in one call: the second's hits
            // are same-statement re-reads.
            let by_host = run(vec![host(write, 1, 2)]).await;
            eprintln!("write {write}: host 1 projection, 2 computes {by_host:?}");
            let log = &by_host[0].1;
            one_mark(log);
            let (hits, _, rereads) = steps(log)[2];
            assert_eq!(hits, rereads, "write {write}: {log:?}");

            // The same call in two statements: the second statement's hits
            // are reuse, with no same-statement re-read, by `CALL` and by
            // the host; the host's second projection is served by hits
            // only, as many as the first's page requests.
            let by_call = run(vec![calls(write, 1), calls(write, 1)]).await;
            let by_host = run(vec![host(write, 1, 1), host(write, 1, 1)]).await;
            eprintln!("write {write}: CALL then CALL {by_call:?}; host then host {by_host:?}");
            assert_eq!(by_call[1].0.2, 0, "write {write}");
            assert_eq!(by_host[1].0.2, by_call[1].0.2, "write {write}");
            assert!(by_call[1].0.0 > 0, "write {write}");
            let (first, second) = (&by_host[0].1, &by_host[1].1);
            assert_ne!(one_mark(first), one_mark(second));
            let (h1, m1, _) = steps(first)[0];
            assert_eq!(steps(second)[0], (h1 + m1, 0, 0), "write {write}");
        }
    });
}

/// rmp #254 (TS-25 Retry on disk): under a cap where the computation on the
/// arrays in memory fails for memory and a `CALL` runs again on disk, the
/// bench API's steps do too, and return the rows of the `CALL`, twice from
/// one projection. They failed with 51N72. Two projection phases show that a
/// `CALL`, or the steps, ran again.
#[cfg(feature = "bench")]
#[test]
fn the_two_step_path_retries_on_disk_as_call_does() {
    use crate::obs::names::algorithms::PROJECTION_DURATION;
    use crate::obs::recording::RecordingSink;
    current(async {
        let dir = graph_dir();
        let sink = Arc::new(RecordingSink::default());
        let options = || Options::new(Arc::new(AllowAll)).with_metrics(sink.clone());
        let db = Database::create(dir.path(), no_flush(), 64 << 20, OWNER, options())
            .await
            .expect("create");
        let s = db.session(OWNER, None, None).await.expect("session");
        let ints = |n: i64| {
            let mut p = Parameters::new();
            p.insert(
                "p".to_string(),
                Value::List((0..n).map(Value::Int).collect()),
            );
            p
        };
        // One node with 40 000 edges to 100 others, and 10 000 without any:
        // the state for the neighbours of one node does not fit beside the
        // arrays.
        for (text, n) in [
            ("INSERT (:V&H {exit: 0})", 0),
            ("FOR i IN $p INSERT (:V&L {exit: 0})", 100),
            ("FOR i IN $p INSERT (:V {exit: 0})", 10_000),
            ("MATCH (h:H), (l:L) FOR i IN $p INSERT (h)-[:E]->(l)", 400),
        ] {
            rows(&s, text, if n == 0 { Parameters::new() } else { ints(n) })
                .await
                .expect(text);
        }
        drop(s);
        db.close().await.unwrap();

        let mut repeated = [0, 0];
        for cap in (12..=32).map(|i| i << 18) {
            for write in [false, true] {
                let db = Database::open(dir.path(), no_flush(), cap, options())
                    .await
                    .expect("open");
                // What a second computation of a write mode finds in the
                // transaction, the writes of the first, a `CALL` does not.
                let host = Arc::new(TwoStep {
                    once: write,
                    ..TwoStep::default()
                });
                let sig = |name| crate::proc::Signature::new(name, vec![], &[]);
                db.register_procedure(sig("test.two_step_read"), host.clone())
                    .unwrap();
                db.register_write_procedure(sig("test.two_step_write"), host.clone())
                    .unwrap();
                let s = db.session(OWNER, None, None).await.expect("session");
                let mut config = vec![("maxIterations", int(3)), ("concurrency", int(1))];
                let (proc, steps) = if write {
                    config.push(("writeProperty", txt("exit")));
                    ("gds.labelPropagation.write", "CALL test.two_step_write()")
                } else {
                    ("gds.labelPropagation.stream", "CALL test.two_step_read()")
                };
                let config = record(&config);
                let projections = |base| {
                    sink.snapshot()
                        .since(base)
                        .samples(PROJECTION_DURATION)
                        .len()
                };
                let base = sink.snapshot();
                let tx = s.begin(TransactionOptions::default()).await.unwrap();
                let (text, ps) = call_text(proc, &[], &config);
                let by_call = match tx.execute(&text, ps).await {
                    Ok(r) => drain(r).await,
                    Err(e) => Err(e),
                };
                let _ = tx.rollback().await;
                let n = projections(&base);
                let base = sink.snapshot();
                let mut ps = Parameters::new();
                ps.insert("configuration".to_string(), config);
                *host.request.lock().unwrap() = Some((proc, ps));
                let tx = s.begin(TransactionOptions::default()).await.unwrap();
                let by_steps = match tx.execute(steps, Parameters::new()).await {
                    Ok(r) => drain(r).await,
                    Err(e) => Err(e),
                };
                let _ = tx.rollback().await;
                println!(
                    "cap {} KiB, {proc}: CALL {:?} rows, {n} projections; steps {:?}, {}",
                    cap >> 10,
                    by_call
                        .as_ref()
                        .map(Vec::len)
                        .map_err(|e| e.code().to_string()),
                    by_steps.as_ref().map(|_| ()).map_err(|e| e.to_string()),
                    projections(&base)
                );
                let outs = std::mem::take(&mut *host.out.lock().unwrap());
                if let (Ok(by_call), 2) = (&by_call, n) {
                    by_steps.unwrap_or_else(|e| panic!("cap {cap}, {proc}: {e}"));
                    assert_eq!(outs.len(), if write { 1 } else { 2 });
                    for rows in &outs {
                        if write {
                            // The columns hold the times of the phases.
                            assert_eq!(rows.len(), by_call.len());
                        } else {
                            assert_eq!(first_difference(by_call, rows), None, "cap {cap}");
                        }
                    }
                    // Near the cap where both fit, the steps may fit alone.
                    repeated[usize::from(write)] += usize::from(projections(&base) == 2);
                }
                drop(s);
                db.close().await.unwrap();
            }
        }
        println!("{repeated:?} calls and steps both ran again on disk");
        assert!(repeated.iter().all(|n| *n > 0), "{repeated:?}");
    });
}
