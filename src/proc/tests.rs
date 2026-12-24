//! Tests of the registry of routines.

use std::collections::BTreeMap;

use super::*;
use crate::algo::AlgoMode;
use crate::proc::builtin::Builtin;

/// How a built-in routine bounds the memory of its rows (FR-LIM-006).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bound {
    /// It returns at most one row.
    One,
    /// It keeps its rows in memory and charges them.
    Charged,
    /// It keeps its rows in a spool, which writes them to a file.
    Spooled,
}

/// The routines that return at most one row: functions and summaries.
const ONE: &[&str] = &[
    "point",
    "point.distance",
    "gds.linkprediction.adamicAdar",
    "gds.linkprediction.commonNeighbors",
    "gds.linkprediction.preferentialAttachment",
    "gds.linkprediction.resourceAllocation",
    "gds.linkprediction.sameCommunity",
    "gds.linkprediction.totalNeighbors",
    "gds.similarity.cosine",
    "gds.similarity.euclidean",
    "gds.similarity.euclideanDistance",
    "gds.similarity.jaccard",
    "gds.similarity.overlap",
    "gds.similarity.pearson",
    "gds.allShortestPaths.delta.write",
    "gds.allShortestPaths.dijkstra.write",
    "gds.allShortestPathsBetweenNodes.write",
    "gds.articleRank.write",
    "gds.articulationPoints.write",
    "gds.bellmanFord.write",
    "gds.betweenness.write",
    "gds.bidirectionalDijkstra.write",
    "gds.cliqueCounting.write",
    "gds.closeness.harmonic.write",
    "gds.closeness.write",
    "gds.condensation.write",
    "gds.connectedComponents.write",
    "gds.degree.write",
    "gds.dominatorsSimpleFast.write",
    "gds.dsaturColoring.write",
    "gds.eccentricity.write",
    "gds.eigenvector.write",
    "gds.greedyFeedbackArcSet.write",
    "gds.hdbscan.write",
    "gds.hits.write",
    "gds.influenceMaximization.celf.write",
    "gds.isBipartiteUndirected.write",
    "gds.k1coloring.write",
    "gds.kShortestPath.write",
    "gds.kSpanningTree.write",
    "gds.kcore.write",
    "gds.kmeans.write",
    "gds.knn.filtered.write",
    "gds.knn.write",
    "gds.labelPropagation.write",
    "gds.leiden.write",
    "gds.localClusteringCoefficient.write",
    "gds.louvain.write",
    "gds.maxFlow.minCost.write",
    "gds.maxFlow.write",
    "gds.maximumMatching.write",
    "gds.modularityOptimization.write",
    "gds.nodeSimilarity.filtered.write",
    "gds.nodeSimilarity.write",
    "gds.pageRank.write",
    "gds.prizeSteinerTree.write",
    "gds.scc.write",
    "gds.shortestPath.astar.write",
    "gds.shortestPath.dijkstra.write",
    "gds.shortestPath.yens.write",
    "gds.sllpa.write",
    "gds.spanningTree.write",
    "gds.spfa.write",
    "gds.steinerTree.write",
    "gds.transitiveClosure.write",
    "gds.transitiveReduction.write",
    "gds.triangleCount.write",
    "gds.unweightedShortestPaths.write",
    "gds.wcc.write",
];

/// The routines that keep their rows charged: the listings and searches of
/// [`builtin`], and the algorithms that return one float per node, whose
/// rows hold the reservation of the two arrays they come from.
const CHARGED: &[&str] = &[
    "show_transactions",
    "show_indexes",
    "show_constraints",
    "show_catalog",
    "point.nodesWithinDistance",
    "point.edgesWithinDistance",
    "gds.articleRank.stream",
    "gds.betweenness.stream",
    "gds.closeness.harmonic.stream",
    "gds.closeness.stream",
    "gds.degree.stream",
    "gds.eigenvector.stream",
    "gds.pageRank.stream",
];

/// The algorithms whose rows are spooled (`algo::OutRows`).
const SPOOLED: &[&str] = &[
    "algo.all_simple_paths",
    "biconnected_components.get",
    "bipartite_matching.max",
    "cugraph.balanced_cut_clustering.get",
    "cugraph.spectral_clustering.get",
    "cycles.get",
    "gds.allShortestPaths.delta.stream",
    "gds.allShortestPaths.dijkstra.stream",
    "gds.allShortestPaths.stream",
    "gds.allShortestPathsBetweenNodes.stream",
    "gds.articulationPoints.stream",
    "gds.bellmanFord.stream",
    "gds.bfs.stream",
    "gds.bidirectionalDijkstra.stream",
    "gds.bridges.stream",
    "gds.cliqueCounting.stream",
    "gds.condensation.stream",
    "gds.conductance.stream",
    "gds.connectedComponents.stream",
    "gds.countSpanningTrees.stream",
    "gds.dag.longestPath.stream",
    "gds.dag.topologicalSort.stream",
    "gds.dfs.stream",
    "gds.dominatorsSimpleFast.stream",
    "gds.dsaturColoring.stream",
    "gds.eccentricity.stream",
    "gds.elementaryCircuits.stream",
    "gds.findNegativeCycle.stream",
    "gds.floydWarshall.stream",
    "gds.girth.stream",
    "gds.greedyFeedbackArcSet.stream",
    "gds.hasPathConnecting.stream",
    "gds.hdbscan.stream",
    "gds.hits.stream",
    "gds.influenceMaximization.celf.stream",
    "gds.isBipartiteUndirected.stream",
    "gds.isDegreeSequenceGraphlike.stream",
    "gds.isIsomorphic.stream",
    "gds.isIsomorphicSubgraph.stream",
    "gds.isTournament.stream",
    "gds.johnson.stream",
    "gds.k1coloring.stream",
    "gds.kShortestPath.stream",
    "gds.kcore.stream",
    "gds.kmeans.stream",
    "gds.knn.filtered.stream",
    "gds.knn.stream",
    "gds.labelPropagation.stream",
    "gds.laplacianMatrix.stream",
    "gds.leiden.stream",
    "gds.localClusteringCoefficient.stream",
    "gds.louvain.stream",
    "gds.maxFlow.minCost.stream",
    "gds.maxFlow.stream",
    "gds.maximalCliques.stream",
    "gds.maximumMatching.stream",
    "gds.maxkcut.stream",
    "gds.modularity.stream",
    "gds.modularityOptimization.stream",
    "gds.nodeSimilarity.filtered.stream",
    "gds.nodeSimilarity.stream",
    "gds.pathExpand.stream",
    "gds.pathSubgraphAll.stream",
    "gds.pathSubgraphNodes.stream",
    "gds.prizeSteinerTree.stream",
    "gds.randomWalk.stream",
    "gds.scc.stream",
    "gds.seidel.stream",
    "gds.shortestPath.astar.stream",
    "gds.shortestPath.dijkstra.stream",
    "gds.shortestPath.yens.stream",
    "gds.sllpa.stream",
    "gds.spanningTree.stream",
    "gds.spfa.stream",
    "gds.steinerTree.stream",
    "gds.transitiveClosure.stream",
    "gds.transitiveReduction.stream",
    "gds.triangleCount.stream",
    "gds.triangles",
    "gds.unweightedShortestPaths.stream",
    "gds.wcc.stream",
    "graph_coloring.color_graph",
    "graph_util.ancestors",
    "graph_util.descendants",
    "katz_centrality.get",
    "neighbors.at_hop",
    "neighbors.by_hop",
    "set_cover.greedy",
    "tsp.solve",
    "vrp.route",
];

/// rmp #415: every built-in routine states here how it bounds the memory of
/// its rows, so none is added without a decision. A list must also fit what
/// the routine's implementation returns.
#[test]
fn every_built_in_routine_bounds_the_memory_of_its_rows() {
    let mut bounds = BTreeMap::new();
    for (names, bound) in [
        (ONE, Bound::One),
        (CHARGED, Bound::Charged),
        (SPOOLED, Bound::Spooled),
    ] {
        for name in names {
            assert_eq!(bounds.insert(*name, bound), None, "{name} is listed twice");
        }
    }
    let registry = Registry::with_builtins();
    for (name, routine) in &registry.map {
        let Some(bound) = bounds.remove(name.as_str()) else {
            panic!("{name} does not state how it bounds the memory of its rows");
        };
        let fits = match &routine.body {
            Body::Function(_) | Body::Gds(_) | Body::Algo(_, AlgoMode::Write) => {
                bound == Bound::One
            }
            Body::Algo(_, AlgoMode::Stream) => bound != Bound::One,
            Body::Builtin(Builtin::Point | Builtin::Distance) => bound == Bound::One,
            Body::Builtin(
                Builtin::ShowTransactions
                | Builtin::ShowIndexes
                | Builtin::ShowConstraints
                | Builtin::ShowCatalog
                | Builtin::NodesWithin
                | Builtin::EdgesWithin,
            ) => bound == Bound::Charged,
            Body::Read(_) | Body::Write(_) => false,
        };
        assert!(fits, "{name} is not {bound:?}");
    }
    assert!(bounds.is_empty(), "no such routine: {bounds:?}");
}
