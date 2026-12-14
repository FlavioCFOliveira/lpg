//! Algorithm tasks (TS-30 Tasks: Algorithms; rmp #120) and their phases
//! (TS-25 Phases; rmp #196).
//!
//! | Task | Measured work | Records |
//! |---|---|---|
//! | `Algorithm(entry[, routine=…][, key=value]…)` | `Session::run_algorithm`: one `CALL`, projection and computation together | result rows |
//! | `AlgorithmProject(entry[, …])` | one `CALL lpg_bench.algo_phases(…, computes = 0)`: the projection build alone (`lpg::bench::algo::project`) | 1 |
//! | `AlgorithmPhases(entry[, computes=R][, …])` | one `CALL lpg_bench.algo_phases(…, R)`: the projection once, then *R* computations on it (`lpg::bench::algo::compute`, or `compute_write` for a `.write` routine) | rows of the *R* computations |
//!
//! `entry` is an inventory number (`083`; its first `.stream` routine, or
//! its only routine) or a routine name (`gds.wcc.stream`). The routine's
//! `configuration` record holds `concurrency` and `randomSeed` from the
//! properties when they are set, and every other `key=value` of the task
//! (an integer, a float, `true`, `false`, a map literal `{k: v, …}` or a
//! string; [`super::parse_value`]); `arg.<name>=value` gives a routine
//! argument outside the configuration. A value `gql:<query>` is the first
//! column of the query's first row, found in the unmeasured `setup` (a
//! node for `sourceNode`, for example); written `"gql:<query>"`, the query
//! may hold top-level commas ([`gql_query`]).
//!
//! **Functions** (entries 107 and 112 to 117, rmp #207). A function
//! routine has no `configuration` parameter (lpg `src/algo/functions.rs`:
//! `vector1, vector2`; `node1, node2, config`; `node1, node2,
//! communityProperty`), and `lpg::Session::run_algorithm` rejects a key the
//! routine lacks with 22N11. For a function every `key=value` (with or
//! without `arg.`) is an argument, `concurrency` and `randomSeed` are not
//! added, and `AlgorithmProject` and `AlgorithmPhases` are refused: a
//! function builds no projection.
//!
//! **Phases.** lpg's bench API splits a run into its projection and its
//! computation, but both steps must run inside one statement (a
//! projection is dropped before the statement that built it ends, rmp
//! #196 DECISION 1600), so they cannot be two tasks of the file. Instead
//! the procedure `lpg_bench.algo_phases`, registered on the database by
//! this module, runs them and returns lpg's figures of each step
//! (`Phase`: elapsed and peak bytes), which are recorded as the run's
//! `phase.projection_ns`, `phase.projection_peak_bytes`,
//! `phase.compute_ns` and `phase.compute_peak_bytes`. `AlgorithmProject`
//! gives the projection's task-level figures (CPU, memory, I/O) alone;
//! `AlgorithmPhases` with several computations shows how the computation
//! repeats on one projection. `Algorithm` runs report the same split from
//! lpg's metrics `algorithm.projection.*` and `algorithm.compute.*` in
//! the run's metric deltas.
//!
//! **Checks.** Each computation's rows give a checksum (multiset: the
//! result order of an algorithm is not defined), recorded as the result
//! check of the routine and its configuration at the data version, so
//! that every `concurrency` and every round must give the same result
//! (FR-ALG-006: every entry returns the same result at every
//! `concurrency`).

use std::sync::Arc;

use lpg::proc::{
    Parameter, ReadContext, ReadProcedure, Rows, Signature, WriteContext, WriteProcedure,
};
use lpg::{Parameters, Value};

use super::read::check_result;
use super::{database, drain, fatal, lease, lpg_err, parse_value, split_params};
use crate::digest::RowDigest;
use crate::task::{CheckItem, PerfTask, Registry, TaskCtx, TaskError, TaskSpec};

/// The 97 inventory entries: number, name, whether parallel, the routine
/// `Algorithm(<number>)` calls, and every routine of the entry. Copied from
/// the table of `lpg::Session::run_algorithm`'s documentation
/// (`src/api/session.rs`, lpg's own code).
pub const ENTRIES: &[(&str, &str, bool, &str, &[&str])] = &[
    (
        "001",
        "Breadth-first search",
        true,
        "gds.bfs.stream",
        &["gds.bfs.stream"],
    ),
    (
        "002",
        "Depth-first search",
        false,
        "gds.dfs.stream",
        &["gds.dfs.stream"],
    ),
    (
        "003",
        "Neighbourhood at hop",
        false,
        "neighbors.at_hop",
        &["neighbors.at_hop", "neighbors.by_hop"],
    ),
    (
        "004",
        "Path expansion and reachable subgraph",
        false,
        "gds.pathExpand.stream",
        &[
            "gds.pathExpand.stream",
            "gds.pathSubgraphNodes.stream",
            "gds.pathSubgraphAll.stream",
        ],
    ),
    (
        "006",
        "Random walk",
        true,
        "gds.randomWalk.stream",
        &["gds.randomWalk.stream"],
    ),
    (
        "007",
        "Topological sort",
        true,
        "gds.dag.topologicalSort.stream",
        &["gds.dag.topologicalSort.stream"],
    ),
    (
        "008",
        "Ancestors and descendants",
        false,
        "graph_util.ancestors",
        &["graph_util.ancestors", "graph_util.descendants"],
    ),
    (
        "009",
        "Reachability test",
        false,
        "gds.hasPathConnecting.stream",
        &["gds.hasPathConnecting.stream"],
    ),
    (
        "011",
        "Dominators",
        false,
        "gds.dominatorsSimpleFast.stream",
        &[
            "gds.dominatorsSimpleFast.stream",
            "gds.dominatorsSimpleFast.write",
        ],
    ),
    (
        "013",
        "Unweighted shortest paths",
        false,
        "gds.unweightedShortestPaths.stream",
        &[
            "gds.unweightedShortestPaths.stream",
            "gds.unweightedShortestPaths.write",
        ],
    ),
    (
        "014",
        "Dijkstra",
        false,
        "gds.shortestPath.dijkstra.stream",
        &[
            "gds.shortestPath.dijkstra.stream",
            "gds.shortestPath.dijkstra.write",
            "gds.allShortestPaths.dijkstra.stream",
            "gds.allShortestPaths.dijkstra.write",
        ],
    ),
    (
        "015",
        "Bidirectional Dijkstra",
        false,
        "gds.bidirectionalDijkstra.stream",
        &[
            "gds.bidirectionalDijkstra.stream",
            "gds.bidirectionalDijkstra.write",
        ],
    ),
    (
        "018",
        "A*",
        false,
        "gds.shortestPath.astar.stream",
        &[
            "gds.shortestPath.astar.stream",
            "gds.shortestPath.astar.write",
        ],
    ),
    (
        "019",
        "Bellman-Ford",
        true,
        "gds.bellmanFord.stream",
        &["gds.bellmanFord.stream", "gds.bellmanFord.write"],
    ),
    (
        "020",
        "Negative-cycle detection",
        false,
        "gds.findNegativeCycle.stream",
        &["gds.findNegativeCycle.stream"],
    ),
    (
        "021",
        "SPFA",
        false,
        "gds.spfa.stream",
        &["gds.spfa.stream", "gds.spfa.write"],
    ),
    (
        "023",
        "Delta-stepping",
        true,
        "gds.allShortestPaths.delta.stream",
        &[
            "gds.allShortestPaths.delta.stream",
            "gds.allShortestPaths.delta.write",
        ],
    ),
    (
        "024",
        "Johnson",
        true,
        "gds.johnson.stream",
        &["gds.johnson.stream"],
    ),
    (
        "025",
        "Floyd-Warshall",
        false,
        "gds.floydWarshall.stream",
        &["gds.floydWarshall.stream"],
    ),
    (
        "026",
        "Seidel",
        false,
        "gds.seidel.stream",
        &["gds.seidel.stream"],
    ),
    (
        "027",
        "All-pairs shortest distances",
        true,
        "gds.allShortestPaths.stream",
        &["gds.allShortestPaths.stream"],
    ),
    (
        "028",
        "All shortest paths between nodes",
        false,
        "gds.allShortestPathsBetweenNodes.stream",
        &[
            "gds.allShortestPathsBetweenNodes.stream",
            "gds.allShortestPathsBetweenNodes.write",
        ],
    ),
    (
        "029",
        "Yen's k shortest paths",
        true,
        "gds.shortestPath.yens.stream",
        &[
            "gds.shortestPath.yens.stream",
            "gds.shortestPath.yens.write",
        ],
    ),
    (
        "030",
        "Length of the k-th shortest path",
        false,
        "gds.kShortestPath.stream",
        &["gds.kShortestPath.stream", "gds.kShortestPath.write"],
    ),
    (
        "031",
        "All simple paths",
        false,
        "algo.all_simple_paths",
        &["algo.all_simple_paths"],
    ),
    (
        "032",
        "Longest path in a DAG",
        true,
        "gds.dag.longestPath.stream",
        &["gds.dag.longestPath.stream"],
    ),
    (
        "034",
        "Degree centrality",
        true,
        "gds.degree.stream",
        &["gds.degree.stream", "gds.degree.write"],
    ),
    (
        "035",
        "Betweenness centrality",
        true,
        "gds.betweenness.stream",
        &["gds.betweenness.stream", "gds.betweenness.write"],
    ),
    (
        "038",
        "Closeness centrality",
        true,
        "gds.closeness.stream",
        &["gds.closeness.stream", "gds.closeness.write"],
    ),
    (
        "039",
        "Harmonic centrality",
        true,
        "gds.closeness.harmonic.stream",
        &[
            "gds.closeness.harmonic.stream",
            "gds.closeness.harmonic.write",
        ],
    ),
    (
        "040",
        "Eigenvector centrality",
        true,
        "gds.eigenvector.stream",
        &["gds.eigenvector.stream", "gds.eigenvector.write"],
    ),
    (
        "041",
        "Katz centrality",
        false,
        "katz_centrality.get",
        &["katz_centrality.get"],
    ),
    (
        "042",
        "PageRank",
        true,
        "gds.pageRank.stream",
        &["gds.pageRank.stream", "gds.pageRank.write"],
    ),
    (
        "043",
        "Personalised PageRank",
        true,
        "gds.pageRank.stream",
        &["gds.pageRank.stream", "gds.pageRank.write"],
    ),
    (
        "044",
        "ArticleRank",
        true,
        "gds.articleRank.stream",
        &["gds.articleRank.stream", "gds.articleRank.write"],
    ),
    (
        "045",
        "HITS",
        true,
        "gds.hits.stream",
        &["gds.hits.stream", "gds.hits.write"],
    ),
    (
        "059",
        "Influence maximisation (CELF)",
        true,
        "gds.influenceMaximization.celf.stream",
        &[
            "gds.influenceMaximization.celf.stream",
            "gds.influenceMaximization.celf.write",
        ],
    ),
    (
        "061",
        "Louvain",
        true,
        "gds.louvain.stream",
        &["gds.louvain.stream", "gds.louvain.write"],
    ),
    (
        "062",
        "Leiden",
        true,
        "gds.leiden.stream",
        &["gds.leiden.stream", "gds.leiden.write"],
    ),
    (
        "063",
        "Label propagation",
        true,
        "gds.labelPropagation.stream",
        &["gds.labelPropagation.stream", "gds.labelPropagation.write"],
    ),
    (
        "064",
        "SLLPA",
        true,
        "gds.sllpa.stream",
        &["gds.sllpa.stream", "gds.sllpa.write"],
    ),
    (
        "065",
        "Modularity optimisation",
        true,
        "gds.modularityOptimization.stream",
        &[
            "gds.modularityOptimization.stream",
            "gds.modularityOptimization.write",
        ],
    ),
    (
        "076",
        "Spectral clustering",
        false,
        "cugraph.spectral_clustering.get",
        &["cugraph.spectral_clustering.get"],
    ),
    (
        "077",
        "Balanced-cut clustering",
        false,
        "cugraph.balanced_cut_clustering.get",
        &["cugraph.balanced_cut_clustering.get"],
    ),
    (
        "078",
        "Approximate maximum k-cut",
        true,
        "gds.maxkcut.stream",
        &["gds.maxkcut.stream"],
    ),
    (
        "080",
        "K-means",
        true,
        "gds.kmeans.stream",
        &["gds.kmeans.stream", "gds.kmeans.write"],
    ),
    (
        "081",
        "HDBSCAN",
        true,
        "gds.hdbscan.stream",
        &["gds.hdbscan.stream", "gds.hdbscan.write"],
    ),
    (
        "082",
        "Partition quality",
        true,
        "gds.modularity.stream",
        &["gds.modularity.stream", "gds.conductance.stream"],
    ),
    (
        "083",
        "Weakly connected components",
        true,
        "gds.wcc.stream",
        &["gds.wcc.stream", "gds.wcc.write"],
    ),
    (
        "084",
        "Connected components",
        false,
        "gds.connectedComponents.stream",
        &[
            "gds.connectedComponents.stream",
            "gds.connectedComponents.write",
        ],
    ),
    (
        "085",
        "Strongly connected components",
        false,
        "gds.scc.stream",
        &["gds.scc.stream", "gds.scc.write"],
    ),
    (
        "086",
        "Condensation",
        false,
        "gds.condensation.stream",
        &["gds.condensation.stream", "gds.condensation.write"],
    ),
    (
        "089",
        "Biconnected components",
        false,
        "biconnected_components.get",
        &["biconnected_components.get"],
    ),
    (
        "090",
        "Articulation points",
        false,
        "gds.articulationPoints.stream",
        &[
            "gds.articulationPoints.stream",
            "gds.articulationPoints.write",
        ],
    ),
    (
        "091",
        "Bridges",
        false,
        "gds.bridges.stream",
        &["gds.bridges.stream"],
    ),
    (
        "093",
        "k-core decomposition",
        true,
        "gds.kcore.stream",
        &["gds.kcore.stream", "gds.kcore.write"],
    ),
    (
        "105",
        "Node similarity",
        true,
        "gds.nodeSimilarity.stream",
        &[
            "gds.nodeSimilarity.stream",
            "gds.nodeSimilarity.write",
            "gds.nodeSimilarity.filtered.stream",
            "gds.nodeSimilarity.filtered.write",
        ],
    ),
    (
        "106",
        "K-nearest neighbours",
        true,
        "gds.knn.stream",
        &[
            "gds.knn.stream",
            "gds.knn.write",
            "gds.knn.filtered.stream",
            "gds.knn.filtered.write",
        ],
    ),
    (
        "107",
        "Vector similarity functions",
        false,
        "gds.similarity.cosine",
        &[
            "gds.similarity.cosine",
            "gds.similarity.pearson",
            "gds.similarity.euclideanDistance",
            "gds.similarity.euclidean",
            "gds.similarity.jaccard",
            "gds.similarity.overlap",
        ],
    ),
    (
        "112",
        "Adamic-Adar",
        false,
        "gds.linkprediction.adamicAdar",
        &["gds.linkprediction.adamicAdar"],
    ),
    (
        "113",
        "Common neighbours",
        false,
        "gds.linkprediction.commonNeighbors",
        &["gds.linkprediction.commonNeighbors"],
    ),
    (
        "114",
        "Preferential attachment",
        false,
        "gds.linkprediction.preferentialAttachment",
        &["gds.linkprediction.preferentialAttachment"],
    ),
    (
        "115",
        "Resource allocation",
        false,
        "gds.linkprediction.resourceAllocation",
        &["gds.linkprediction.resourceAllocation"],
    ),
    (
        "116",
        "Same community",
        false,
        "gds.linkprediction.sameCommunity",
        &["gds.linkprediction.sameCommunity"],
    ),
    (
        "117",
        "Total neighbours",
        false,
        "gds.linkprediction.totalNeighbors",
        &["gds.linkprediction.totalNeighbors"],
    ),
    (
        "120",
        "Triangle count and listing",
        true,
        "gds.triangleCount.stream",
        &[
            "gds.triangleCount.stream",
            "gds.triangleCount.write",
            "gds.triangles",
        ],
    ),
    (
        "121",
        "Clustering coefficient",
        true,
        "gds.localClusteringCoefficient.stream",
        &[
            "gds.localClusteringCoefficient.stream",
            "gds.localClusteringCoefficient.write",
        ],
    ),
    (
        "123",
        "Eccentricity and related measures",
        false,
        "gds.eccentricity.stream",
        &["gds.eccentricity.stream", "gds.eccentricity.write"],
    ),
    (
        "128",
        "Girth",
        false,
        "gds.girth.stream",
        &["gds.girth.stream"],
    ),
    (
        "143",
        "Laplacian matrix",
        false,
        "gds.laplacianMatrix.stream",
        &["gds.laplacianMatrix.stream"],
    ),
    (
        "147",
        "Minimum spanning tree",
        false,
        "gds.spanningTree.stream",
        &["gds.spanningTree.stream", "gds.spanningTree.write"],
    ),
    (
        "149",
        "k-spanning tree",
        false,
        "gds.kSpanningTree.write",
        &["gds.kSpanningTree.write"],
    ),
    (
        "151",
        "Number of spanning trees",
        false,
        "gds.countSpanningTrees.stream",
        &["gds.countSpanningTrees.stream"],
    ),
    (
        "153",
        "Steiner tree",
        true,
        "gds.steinerTree.stream",
        &["gds.steinerTree.stream", "gds.steinerTree.write"],
    ),
    (
        "154",
        "Prize-collecting Steiner tree",
        false,
        "gds.prizeSteinerTree.stream",
        &["gds.prizeSteinerTree.stream", "gds.prizeSteinerTree.write"],
    ),
    (
        "155",
        "Maximum flow",
        true,
        "gds.maxFlow.stream",
        &["gds.maxFlow.stream", "gds.maxFlow.write"],
    ),
    (
        "157",
        "Minimum-cost flow",
        false,
        "gds.maxFlow.minCost.stream",
        &["gds.maxFlow.minCost.stream", "gds.maxFlow.minCost.write"],
    ),
    (
        "161",
        "Maximum and maximal matching",
        false,
        "gds.maximumMatching.stream",
        &["gds.maximumMatching.stream", "gds.maximumMatching.write"],
    ),
    (
        "163",
        "Bipartite matching",
        false,
        "bipartite_matching.max",
        &["bipartite_matching.max"],
    ),
    (
        "169",
        "Maximal cliques",
        false,
        "gds.maximalCliques.stream",
        &["gds.maximalCliques.stream"],
    ),
    (
        "171",
        "Clique counting",
        true,
        "gds.cliqueCounting.stream",
        &["gds.cliqueCounting.stream", "gds.cliqueCounting.write"],
    ),
    (
        "173",
        "Greedy colouring",
        false,
        "graph_coloring.color_graph",
        &["graph_coloring.color_graph"],
    ),
    (
        "174",
        "DSatur colouring",
        false,
        "gds.dsaturColoring.stream",
        &["gds.dsaturColoring.stream", "gds.dsaturColoring.write"],
    ),
    (
        "176",
        "K-1 colouring",
        true,
        "gds.k1coloring.stream",
        &["gds.k1coloring.stream", "gds.k1coloring.write"],
    ),
    (
        "177",
        "Greedy feedback arc set",
        false,
        "gds.greedyFeedbackArcSet.stream",
        &[
            "gds.greedyFeedbackArcSet.stream",
            "gds.greedyFeedbackArcSet.write",
        ],
    ),
    (
        "178",
        "Set cover",
        false,
        "set_cover.greedy",
        &["set_cover.greedy"],
    ),
    (
        "180",
        "Cycle detection",
        false,
        "cycles.get",
        &["cycles.get"],
    ),
    (
        "181",
        "Simple-cycle enumeration",
        false,
        "gds.elementaryCircuits.stream",
        &["gds.elementaryCircuits.stream"],
    ),
    (
        "187",
        "Travelling salesman",
        false,
        "tsp.solve",
        &["tsp.solve"],
    ),
    ("188", "Vehicle routing", false, "vrp.route", &["vrp.route"]),
    (
        "189",
        "Graph isomorphism",
        false,
        "gds.isIsomorphic.stream",
        &["gds.isIsomorphic.stream"],
    ),
    (
        "190",
        "Subgraph isomorphism",
        false,
        "gds.isIsomorphicSubgraph.stream",
        &["gds.isIsomorphicSubgraph.stream"],
    ),
    (
        "194",
        "Bipartiteness",
        false,
        "gds.isBipartiteUndirected.stream",
        &[
            "gds.isBipartiteUndirected.stream",
            "gds.isBipartiteUndirected.write",
        ],
    ),
    (
        "203",
        "Tournament tests",
        false,
        "gds.isTournament.stream",
        &["gds.isTournament.stream"],
    ),
    (
        "204",
        "Degree-sequence realisability",
        false,
        "gds.isDegreeSequenceGraphlike.stream",
        &["gds.isDegreeSequenceGraphlike.stream"],
    ),
    (
        "205",
        "Transitive closure",
        false,
        "gds.transitiveClosure.stream",
        &[
            "gds.transitiveClosure.stream",
            "gds.transitiveClosure.write",
        ],
    ),
    (
        "206",
        "Transitive reduction",
        false,
        "gds.transitiveReduction.stream",
        &[
            "gds.transitiveReduction.stream",
            "gds.transitiveReduction.write",
        ],
    ),
];

/// The routine of `entry`: an inventory number or a routine name.
///
/// # Errors
///
/// An unknown inventory number.
pub fn routine_of(entry: &str) -> Result<&str, String> {
    if entry.chars().all(|c| c.is_ascii_digit()) {
        let n = format!("{:0>3}", entry);
        return ENTRIES
            .iter()
            .find(|e| e.0 == n)
            .map(|e| e.3)
            .ok_or_else(|| format!("no inventory entry {n}"));
    }
    Ok(entry)
}

/// Whether `routine` is a function routine: a routine of entries 107 or
/// 112 to 117, the routines lpg's `is_function` names
/// (`src/algo/functions.rs`: the `gds.similarity.` and
/// `gds.linkprediction.` families).
#[must_use]
pub fn is_function(routine: &str) -> bool {
    ENTRIES
        .iter()
        .filter(|e| matches!(e.0, "107" | "112" | "113" | "114" | "115" | "116" | "117"))
        .any(|e| e.4.contains(&routine))
}

/// The procedure's name, read-only form.
pub const PHASES: &str = "lpg_bench.algo_phases";

/// The procedure's name, write form.
pub const PHASES_WRITE: &str = "lpg_bench.algo_phases_write";

const COLUMNS: &[&str] = &["step", "ns", "peakBytes", "rows", "checksum"];

fn signature(name: &str) -> Signature {
    Signature::new(
        name,
        vec![
            Parameter::new("procedure"),
            Parameter::new("parameters"),
            Parameter::with_default("computes", Value::Int(1)),
        ],
        COLUMNS,
    )
}

fn args_of(args: &[Value]) -> Result<(String, Parameters, u64), lpg::Error> {
    let name = match args.first() {
        Some(Value::String(s)) => s.to_string(),
        _ => return Err(invalid("procedure must be a string")),
    };
    let params: Parameters = match args.get(1) {
        Some(Value::Record(f)) => f.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(),
        _ => return Err(invalid("parameters must be a record")),
    };
    let computes = match args.get(2) {
        Some(Value::Int(n)) if *n >= 0 => u64::try_from(*n).unwrap_or(0),
        _ => return Err(invalid("computes must be an integer ≥ 0")),
    };
    Ok((name, params, computes))
}

fn invalid(what: &str) -> lpg::Error {
    lpg::Error::new(
        lpg::gqlstatus::codes::C22N11,
        format!("invalid argument: lpg_bench.algo_phases: {what}"),
    )
}

#[allow(clippy::cast_possible_wrap)]
fn step_row(step: &str, ns: u128, peak: u64, rows: u64, checksum: &str) -> Vec<Value> {
    vec![
        Value::string(step),
        Value::Int(i64::try_from(ns).unwrap_or(i64::MAX)),
        Value::Int(i64::try_from(peak).unwrap_or(i64::MAX)),
        Value::Int(i64::try_from(rows).unwrap_or(i64::MAX)),
        Value::string(checksum),
    ]
}

fn digest_rows(rows: Rows) -> Result<RowDigest, lpg::Error> {
    let mut d = RowDigest::new(false);
    for r in rows {
        d.add(&r?);
    }
    Ok(d)
}

struct Phases;

impl ReadProcedure for Phases {
    fn call(&self, cx: &mut ReadContext<'_>, args: &[Value]) -> Result<Rows, lpg::Error> {
        let (name, params, computes) = args_of(args)?;
        let mut p = lpg::bench::algo::project(cx, &name, params)?;
        let ph = p.phase().unwrap_or_default();
        let mut out = vec![step_row(
            "projection",
            ph.elapsed.as_nanos(),
            ph.peak_bytes,
            0,
            "",
        )];
        for _ in 0..computes {
            let (rows, phase) = lpg::bench::algo::compute(cx, &mut p)?;
            let d = digest_rows(rows)?;
            let n = d.rows();
            out.push(step_row(
                "compute",
                phase.elapsed.as_nanos(),
                phase.peak_bytes,
                n,
                &d.finish(),
            ));
        }
        drop(p);
        Ok(Box::new(out.into_iter().map(Ok)))
    }
}

struct PhasesWrite;

impl WriteProcedure for PhasesWrite {
    fn call(&self, cx: &mut WriteContext<'_>, args: &[Value]) -> Result<Rows, lpg::Error> {
        let (name, params, computes) = args_of(args)?;
        let mut p = lpg::bench::algo::project(cx, &name, params)?;
        let ph = p.phase().unwrap_or_default();
        let mut out = vec![step_row(
            "projection",
            ph.elapsed.as_nanos(),
            ph.peak_bytes,
            0,
            "",
        )];
        for _ in 0..computes {
            let (rows, phase) = lpg::bench::algo::compute_write(cx, &mut p)?;
            let d = digest_rows(rows)?;
            let n = d.rows();
            out.push(step_row(
                "compute",
                phase.elapsed.as_nanos(),
                phase.peak_bytes,
                n,
                &d.finish(),
            ));
        }
        drop(p);
        Ok(Box::new(out.into_iter().map(Ok)))
    }
}

/// Registers the two procedures on the run's open database, once per
/// open.
fn ensure_procs(run: &crate::run::PerfRunData) -> Result<(), TaskError> {
    if run.ext().procs_registered() {
        return Ok(());
    }
    let db = database(run)?;
    register_procs(&db).map_err(|(name, e)| lpg_err(&format!("register {name}"), &e))?;
    run.ext().set_procs_registered(true);
    Ok(())
}

/// The procedure that runs the projection and `computes` computations of
/// `routine`: [`PHASES_WRITE`] for a `.write` routine, else [`PHASES`].
#[must_use]
pub fn phases_procedure(routine: &str) -> &'static str {
    if routine.ends_with(".write") {
        PHASES_WRITE
    } else {
        PHASES
    }
}

/// Registers [`PHASES`] and [`PHASES_WRITE`] on `db` (`run --check` uses
/// them on its empty database too); a procedure already registered on
/// this handle is kept.
///
/// # Errors
///
/// The name of the procedure lpg refused, and lpg's error.
pub fn register_procs(db: &lpg::Database) -> Result<(), (&'static str, lpg::Error)> {
    for (name, r) in [
        (
            PHASES,
            db.register_procedure(signature(PHASES), Arc::new(Phases)),
        ),
        (
            PHASES_WRITE,
            db.register_write_procedure(signature(PHASES_WRITE), Arc::new(PhasesWrite)),
        ),
    ] {
        match r {
            Ok(()) => {}
            // Already registered on this handle.
            Err(e) if db.routines().iter().any(|n| n == name) => {
                let _ = e;
            }
            Err(e) => return Err((name, e)),
        }
    }
    Ok(())
}

/// Which algorithm task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Call,
    Project,
    Phases(u64),
}

#[derive(Clone)]
struct AlgoTask {
    mode: Mode,
    /// The stated time complexity of the entry (rmp #128 study table).
    complexity: Option<String>,
    routine: String,
    function: bool,
    config: Vec<(String, String)>,
    args: Vec<(String, String)>,
    expected: Option<String>,
    resolved: Option<Parameters>,
}

/// The stated time complexity of every entry, generated from the rmp #128
/// study table by `algs/algorithms/gen_algs.py` (coordinator DECISION 1617
/// point 3): `entry<TAB>complexity`.
pub const COMPLEXITY_TABLE: &str = include_str!("../../algs/algorithms/complexity.tsv");

/// The stated time complexity of inventory entry `number` (`083`), a
/// reference `as NNN` resolved; `None` when the table has no row.
#[must_use]
pub fn stated_complexity(number: &str) -> Option<String> {
    let mut n = number.to_owned();
    for _ in 0..4 {
        let text = COMPLEXITY_TABLE
            .lines()
            .filter(|l| !l.starts_with('#'))
            .find_map(|l| l.split_once('\t').filter(|(k, _)| *k == n).map(|(_, v)| v))?;
        match text
            .strip_prefix("as ")
            .map(|r| r.split([',', ' ']).next().unwrap_or(""))
        {
            Some(r) if r.len() >= 3 && r[..3].chars().all(|c| c.is_ascii_digit()) => {
                n = r.to_owned();
            }
            _ => return Some(text.to_owned()),
        }
    }
    None
}

/// The query of a `gql:<query>` parameter value, written bare or inside
/// double quotes (`"gql:…"`): a quoted query may hold top-level commas,
/// which a bare one cannot (they separate task parameters), as the
/// projected sort key of `RETURN n, n.id AS k ORDER BY k LIMIT 1` needs
/// (lpg refuses a sort key it does not project: 42001, GQ14 and GA07; rmp
/// #207 FINDING).
#[must_use]
pub fn gql_query(text: &str) -> Option<&str> {
    let t = text.trim();
    let t = t
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(t);
    t.strip_prefix("gql:")
}

/// The parameters of a call of a routine (module documentation): unless
/// `function`, the `configuration` record holds `concurrency` and
/// `randomSeed` from `property` when set and not given in `config`, then
/// every `config` pair; every `args` pair is an argument. `value` gives
/// the value of a parameter text.
///
/// # Errors
///
/// A malformed property value (fatal), or `value`'s error.
pub fn call_parameters(
    function: bool,
    property: &dyn Fn(&str) -> Option<String>,
    config: &[(String, String)],
    args: &[(String, String)],
    value: &mut dyn FnMut(&str) -> Result<Value, TaskError>,
) -> Result<Parameters, TaskError> {
    let mut p = Parameters::new();
    if !function {
        let mut cfg: Vec<(Arc<str>, Value)> = Vec::new();
        for k in ["concurrency", "randomSeed"] {
            if let Some(v) = property(k)
                && !config.iter().any(|(c, _)| c == k)
            {
                cfg.push((Arc::from(k), parse_value(&v).map_err(fatal)?));
            }
        }
        for (k, v) in config {
            cfg.push((Arc::from(k.as_str()), value(v)?));
        }
        p.insert("configuration".into(), Value::Record(cfg.into()));
    }
    for (k, v) in args {
        p.insert(k.clone(), value(v)?);
    }
    Ok(p)
}

impl AlgoTask {
    fn write_mode(&self) -> bool {
        self.routine.ends_with(".write")
    }

    /// The value of a parameter text: `gql:<query>` runs the query.
    fn value(&self, ctx: &TaskCtx<'_>, text: &str) -> Result<Value, TaskError> {
        let Some(gql) = gql_query(text) else {
            return parse_value(text).map_err(fatal);
        };
        let l = lease(ctx.run)?;
        let r = ctx.run.block_on(async {
            let mut st = l.session().execute(gql, Parameters::new()).await?;
            let mut v = None;
            while let Some(row) = st.next().await? {
                if v.is_none() {
                    v = row.into_iter().next();
                }
            }
            Ok::<_, lpg::Error>(v)
        });
        l.release(ctx.run);
        r.map_err(|e| lpg_err(gql, &e))?
            .ok_or_else(|| fatal(format!("{gql} returned no row")))
    }
}

impl PerfTask for AlgoTask {
    fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        let p = call_parameters(
            self.function,
            &|k| ctx.run.config().get_str(k).map(str::to_owned),
            &self.config,
            &self.args,
            &mut |v| self.value(ctx, v),
        )?;
        self.resolved = Some(p);
        if self.mode != Mode::Call {
            ensure_procs(ctx.run)?;
        }
        Ok(())
    }

    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let params = self
            .resolved
            .take()
            .ok_or_else(|| fatal("setup did not run"))?;
        if let Some(c) = &self.complexity {
            crate::ext::record_text(ctx, "complexity", c);
        }
        // The check key leaves `concurrency` out: every entry returns the
        // same result at every `concurrency` (FR-ALG-006), which the check
        // then verifies across the rounds of a concurrency sweep.
        let ident = format!("{} {:?}", self.routine, without_concurrency(&params));
        let v0 = ctx.run.ext().data_version();
        let l = lease(ctx.run)?;
        let run = ctx.run;
        let r = match self.mode {
            Mode::Call => run
                .block_on(async {
                    let st = l.session().run_algorithm(&self.routine, params).await?;
                    drain(st, false).await
                })
                .map(|(d, _)| (vec![d], Vec::new())),
            Mode::Project | Mode::Phases(_) => {
                let computes = match self.mode {
                    Mode::Phases(n) => n,
                    _ => 0,
                };
                let proc_name = phases_procedure(&self.routine);
                let rec: Vec<(Arc<str>, Value)> = params
                    .into_iter()
                    .map(|(k, v)| (Arc::from(k.as_str()), v))
                    .collect();
                let call = Parameters::from([
                    ("procedure".to_owned(), Value::string(&self.routine)),
                    ("parameters".to_owned(), Value::Record(rec.into())),
                    (
                        "computes".to_owned(),
                        Value::Int(i64::try_from(computes).unwrap_or(i64::MAX)),
                    ),
                ]);
                run.block_on(async {
                    let mut st = l
                        .session()
                        .execute(
                            &format!("CALL {proc_name}($procedure, $parameters, $computes)"),
                            call,
                        )
                        .await?;
                    let mut steps = Vec::new();
                    while let Some(row) = st.next().await? {
                        steps.push(row);
                    }
                    Ok((Vec::new(), steps))
                })
            }
        };
        l.release(run);
        let (digests, steps) = r.map_err(|e| lpg_err(&self.routine, &e))?;
        if self.write_mode() {
            run.ext().bump_data();
        }
        let key = format!("algorithm | {ident}");
        let mut records = 0;
        for d in digests {
            records += d.rows();
            check_result(ctx, &key, &d.finish(), v0, self.expected.as_deref())?;
        }
        for s in &steps {
            let int = |i: usize| match s.get(i) {
                Some(Value::Int(n)) => u64::try_from(*n).unwrap_or(0),
                _ => 0,
            };
            #[allow(clippy::cast_precision_loss)]
            match s.first() {
                Some(Value::String(t)) if &**t == "projection" => {
                    crate::ext::record(ctx, "phase.projection_ns", int(1) as f64);
                    crate::ext::record(ctx, "phase.projection_peak_bytes", int(2) as f64);
                }
                Some(Value::String(t)) if &**t == "compute" => {
                    crate::ext::record(ctx, "phase.compute_ns", int(1) as f64);
                    crate::ext::record(ctx, "phase.compute_peak_bytes", int(2) as f64);
                    crate::ext::record(ctx, "phase.computes", 1.0);
                    records += int(3);
                    if let Some(Value::String(c)) = s.get(4) {
                        check_result(ctx, &key, c, v0, self.expected.as_deref())?;
                    }
                }
                _ => {}
            }
        }
        Ok(if self.mode == Mode::Project {
            1
        } else {
            records
        })
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        let mut c = self.clone();
        c.resolved = None;
        Box::new(c)
    }

    fn log_message(&self, runs: u64) -> String {
        format!("{} runs of {}", runs, self.routine)
    }

    fn check_items(&self) -> Vec<CheckItem> {
        let mut out: Vec<CheckItem> = self
            .config
            .iter()
            .chain(&self.args)
            .filter_map(|(k, v)| {
                gql_query(v).map(|g| CheckItem::Gql {
                    what: format!("{k}=gql:"),
                    text: g.to_owned(),
                    bind: false,
                })
            })
            .collect();
        out.push(CheckItem::Algorithm {
            routine: self.routine.clone(),
            function: self.function,
            config: self.config.clone(),
            args: self.args.clone(),
        });
        out
    }
}

/// `params` with `concurrency` removed from its `configuration` record.
fn without_concurrency(params: &Parameters) -> Parameters {
    let mut p = params.clone();
    if let Some(Value::Record(f)) = p.get("configuration") {
        let kept: Vec<(Arc<str>, Value)> = f
            .iter()
            .filter(|(k, _)| &**k != "concurrency")
            .cloned()
            .collect();
        p.insert("configuration".into(), Value::Record(kept.into()));
    }
    p
}

fn algo(spec: &TaskSpec, mode: Mode) -> Result<Box<dyn PerfTask>, String> {
    let (pos, named) = split_params(spec.params.as_deref());
    let entry = pos.first().ok_or("needs an entry: Algorithm(083)")?;
    let routine = named
        .get("routine")
        .cloned()
        .map_or_else(|| routine_of(entry).map(str::to_owned), Ok)?;
    let function = is_function(&routine);
    if function && mode != Mode::Call {
        return Err(format!(
            "{routine} is a function: it builds no projection, so only Algorithm runs it"
        ));
    }
    let mut config = Vec::new();
    let mut args = Vec::new();
    let mut mode = mode;
    for (k, v) in &named {
        // A malformed map literal fails here, so that `--check` sees it.
        if gql_query(v).is_none() {
            parse_value(v).map_err(|e| format!("{k}: {e}"))?;
        }
        match k.as_str() {
            "routine" | "expected" => {}
            "computes" => {
                if let Mode::Phases(_) = mode {
                    mode = Mode::Phases(v.parse().map_err(|e| format!("computes: {e}"))?);
                } else {
                    return Err("computes applies to AlgorithmPhases only".into());
                }
            }
            k if k.starts_with("arg.") => args.push((k[4..].to_owned(), v.clone())),
            k if function => args.push((k.to_owned(), v.clone())),
            k => config.push((k.to_owned(), v.clone())),
        }
    }
    let number = if entry.chars().all(|c| c.is_ascii_digit()) {
        Some(format!("{entry:0>3}"))
    } else {
        ENTRIES
            .iter()
            .find(|e| e.4.contains(&routine.as_str()))
            .map(|e| e.0.to_owned())
    };
    Ok(Box::new(AlgoTask {
        mode,
        complexity: number.as_deref().and_then(stated_complexity),
        function,
        routine,
        config,
        args,
        expected: named.get("expected").cloned(),
        resolved: None,
    }))
}

/// Registers the algorithm tasks.
pub fn register(r: &mut Registry) {
    r.register("Algorithm", |s: &TaskSpec| algo(s, Mode::Call));
    r.register("AlgorithmProject", |s: &TaskSpec| algo(s, Mode::Project));
    r.register("AlgorithmPhases", |s: &TaskSpec| algo(s, Mode::Phases(1)));
}
