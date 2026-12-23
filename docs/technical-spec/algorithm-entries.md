---
title: Graph-algorithm entries
status: draft
last-reviewed: 2026-12-10
related:
  - algorithms.md
  - ../functional-spec/graph-algorithms.md
  - ../evidence/planning/sprint-5-reuse-map.md
---

# Graph-algorithm entries

Per-entry tables of [TS-25](algorithms.md#ts-25-graph-algorithms), one row for each of the 97 entries of the [inventory](../functional-spec/graph-algorithms.md). TS-25 states the rules; this file applies them entry by entry.

## Parallel classification

Rule: TS-25 Parallelism. Evidence per entry: [reuse map](../evidence/planning/sprint-5-reuse-map.md) §2, which gives the full path and line of each reference; GDS paths are relative to `algo/src/main/java/org/neo4j/gds/` of GDS @ `417d7ecf973d`, `doc/` to its documentation sources. "Measured" rows: GDS 2026.09.0 run in `neo4j:2026.09.0-community` on a graph from `gds.graph.generate` (300 000 nodes, power-law degrees, average degree 10; 40 000 nodes for ALG-081), Neo4j JVM CPU time over wall time at `concurrency` 1 and 4 (rmp #62; the PageRank control gave 1.22 and 2.34). The ratio shows that a run used more than one core; it is not a timing of lpg.

**Parallel: 38 entries. Single-thread: 59 entries.**

| ALG | Name | Parallel | Reference |
|---|---|---|---|
| 001 | Breadth-first search | yes | GDS `paths/traverse/BFS.java:210` (`ParallelUtil.run`) |
| 002 | Depth-first search | no | GDS `doc/.../dfs.adoc:7` `:sequential: true` |
| 003 | Neighbourhood at hop | no | MAGE `neighbors` has no thread code; no G, P or A source |
| 004 | Path expansion and reachable subgraph | no | MAGE `path` has no thread code |
| 006 | Random walk | yes | GDS `traversal/RandomWalk*.java` (`RunWithConcurrency`, `ExecutorService`) |
| 007 | Topological sort | yes | GDS `dag/topologicalsort/TopologicalSort.java:99,120` |
| 008 | Ancestors and descendants | no | MAGE `graph_util` has no thread code |
| 009 | Reachability test | no | petgraph `has_path_connecting` is sequential |
| 011 | Dominators | no | petgraph `dominators::simple_fast` is sequential |
| 013 | Unweighted shortest paths | no | Memgraph built-in BFS cursors, no parallel code (`operator.cpp:2477-2745`) |
| 014 | Dijkstra | no | GDS `doc/.../dijkstra-single-source.adoc:9,28` sequential |
| 015 | Bidirectional Dijkstra | no | petgraph `bidirectional_dijkstra` is sequential |
| 018 | A* | no | GDS `doc/.../astar.adoc:33` "executed using a single thread" |
| 019 | Bellman-Ford | yes | GDS `paths/bellmanford/BellmanFord.java:108,115` (`RunWithConcurrency`) |
| 020 | Negative-cycle detection | no | petgraph `find_negative_cycle` is sequential |
| 021 | SPFA | no | petgraph `spfa` is sequential |
| 023 | Delta-stepping | yes | GDS `paths/delta/DeltaStepping.java`; `doc/.../delta-single-source.adoc:48` |
| 024 | Johnson | yes | petgraph `parallel_johnson` (`johnson.rs:203`, feature `rayon`) |
| 025 | Floyd-Warshall | no | petgraph and graphalgs are sequential |
| 026 | Seidel | no | graphalgs has no parallel code |
| 027 | All-pairs shortest distances | yes | GDS `allshortestpaths/MSBFSAllShortestPaths.java:73` |
| 028 | All shortest paths between nodes | no | Memgraph `ExpandAllShortestPathsCursor` (`operator.cpp:3637`), no parallel code |
| 029 | Yen's k shortest paths | yes | GDS `paths/yens/Yens.java:111`; `doc/.../yens.adoc:32` |
| 030 | Length of the k-th shortest path | no | petgraph `k_shortest_path` is sequential |
| 031 | All simple paths | no | petgraph sequential; MAGE `algo` has no thread code |
| 032 | Longest path in a DAG | yes | GDS `dag/longestPath/DagLongestPath.java:95` |
| 034 | Degree centrality | yes | GDS `degree/DegreeCentrality.java:166-172` |
| 035 | Betweenness centrality | yes | GDS `betweenness/*`; MAGE `std::thread` |
| 038 | Closeness centrality | yes | GDS `closeness/ClosenessCentrality.java` |
| 039 | Harmonic centrality | yes | GDS `harmonic/HarmonicCentrality.java` |
| 040 | Eigenvector centrality | yes | GDS `pagerank/EigenvectorComputation.java` run by `PageRankAlgorithm.java` |
| 041 | Katz centrality | no | MAGE `katz_centrality` has no thread code |
| 042 | PageRank | yes | petgraph `parallel_page_rank` (`page_rank.rs:133`); GDS; MAGE |
| 043 | Personalised PageRank | yes | GDS PageRank with `sourceNodes` (`doc/.../page-rank.adoc:574-591`), the same parallel `PageRankAlgorithm` as ALG-042 |
| 044 | ArticleRank | yes | GDS `PageRankAlgorithm.java` |
| 045 | HITS | yes | GDS `hits/Hits.java:55` (Pregel) |
| 059 | Influence maximisation (CELF) | yes | GDS `influenceMaximization/ICLazyForwardMC.java` |
| 061 | Louvain | yes | GDS `louvain/Louvain.java`; MAGE OpenMP |
| 062 | Leiden | yes | GDS `leiden/*`; MAGE `leiden.cpp` (`std::thread`) |
| 063 | Label propagation | yes | GDS `labelpropagation/LabelPropagation.java:118` |
| 064 | SLLPA | yes | GDS `sllpa/*` (Pregel) |
| 065 | Modularity optimisation | yes | GDS `modularityoptimization/ModularityManager.java:61-72` |
| 076 | Spectral clustering | no | only MAGE cuGraph, GPU-only (item A) |
| 077 | Balanced-cut clustering | no | only MAGE cuGraph, GPU-only (item A) |
| 078 | Approximate maximum k-cut | yes | GDS `approxmaxkcut/PlaceNodesRandomly.java:89`; `doc/.../approx-max-k-cut.adoc:51` |
| 080 | K-means | yes | GDS `kmeans/Kmeans.java` (`RunWithConcurrency`) |
| 081 | HDBSCAN | yes | measured on 40 000 nodes: CPU/wall 2.14 at `concurrency` 1, 5.04 at 4, wall time 6.86 s and 1.66 s; GDS documentation, HDBSCAN page; no class in the open source |
| 082 | Partition quality | yes | GDS `modularity/ModularityCalculator.java:82-95`, `conductance/Conductance.java:104-110` |
| 083 | Weakly connected components | yes | GDS `wcc/*`; `doc/.../wcc.adoc:29-30` |
| 084 | Connected components | no | petgraph `connected_components` is sequential |
| 085 | Strongly connected components | no | GDS `scc/Scc.java` has no concurrency; petgraph sequential |
| 086 | Condensation | no | petgraph `condensation` is sequential |
| 089 | Biconnected components | no | MAGE `biconnected_components` has no thread code |
| 090 | Articulation points | no | GDS `doc/.../articulation-points.adoc:7` sequential |
| 091 | Bridges | no | GDS `doc/.../bridges.adoc:7` sequential |
| 093 | k-core decomposition | yes | GDS `kcore/KCoreDecomposition.java:78,119` |
| 105 | Node similarity | yes | GDS `similarity/nodesim/NodeSimilarity.java` (`ExecutorService`) |
| 106 | K-nearest neighbours | yes | GDS `similarity/knn/Knn.java`; MAGE `knn.hpp` |
| 107 | Vector similarity functions | no | scalar functions |
| 112 | Adamic-Adar | no | GDS scalar function |
| 113 | Common neighbours | no | GDS scalar function |
| 114 | Preferential attachment | no | GDS scalar function |
| 115 | Resource allocation | no | GDS scalar function |
| 116 | Same community | no | GDS scalar function |
| 117 | Total neighbours | no | GDS scalar function |
| 120 | Triangle count and listing | yes | GDS `triangle/IntersectingTriangleCount.java` (`ExecutorService`) |
| 121 | Clustering coefficient | yes | GDS `triangle/LocalClusteringCoefficient.java:99` |
| 123 | Eccentricity and related measures | no | graphalgs has no parallel code |
| 128 | Girth | no | graphalgs has no parallel code |
| 143 | Laplacian matrix | no | graphalgs has no parallel code |
| 147 | Minimum spanning tree | no | GDS `doc/.../minimum-weight-spanning-tree.adoc:8,42` |
| 149 | k-spanning tree | no | GDS `doc/.../k-minimum-weight-spanning-tree.adoc:9` sequential |
| 151 | Number of spanning trees | no | graphalgs has no parallel code |
| 153 | Steiner tree | yes | GDS `steiner/ShortestPathsSteinerAlgorithm.java` (`ExecutorService`); `doc/.../directed-steiner-tree.adoc:28` (item C) |
| 154 | Prize-collecting Steiner tree | no | GDS `pricesteiner/` has no concurrency |
| 155 | Maximum flow | yes | GDS documentation, Max Flow page: "based on a parallel push-relabel algorithm"; measured CPU/wall 1.12 at `concurrency` 1, 1.24 at 4 |
| 157 | Minimum-cost flow | no | measured: CPU/wall 1.01 at `concurrency` 1 and at 4 over runs of 150 s and 173 s; the documentation's `concurrency` wording is the generic one (reuse map §5 point 1) |
| 161 | Maximum and maximal matching | no | petgraph matching is sequential |
| 163 | Bipartite matching | no | MAGE `bipartite_matching` has no thread code |
| 169 | Maximal cliques | no | petgraph `maximal_cliques` is sequential |
| 171 | Clique counting | yes | measured: CPU/wall 1.32 at `concurrency` 1, 3.97 at 4; GDS documentation, Clique Counting page |
| 173 | Greedy colouring | no | the NetworkX strategies are sequential; MAGE's metaheuristic is not provided (item B) |
| 174 | DSatur colouring | no | petgraph `dsatur_coloring` is sequential |
| 176 | K-1 colouring | yes | GDS `k1coloring/K1Coloring.java:173-180` |
| 177 | Greedy feedback arc set | no | petgraph `greedy_feedback_arc_set` is sequential |
| 178 | Set cover | no | MAGE `set_cover.py` greedy is sequential |
| 180 | Cycle detection | no | petgraph sequential; MAGE `cycles` has no thread code |
| 181 | Simple-cycle enumeration | no | graphalgs has no parallel code |
| 187 | Travelling salesman | no | MAGE `tsp.py` is sequential |
| 188 | Vehicle routing | no | MAGE `vrp.py` is sequential |
| 189 | Graph isomorphism | no | petgraph VF2 is sequential |
| 190 | Subgraph isomorphism | no | petgraph VF2 is sequential |
| 194 | Bipartiteness | no | petgraph `is_bipartite_undirected` is sequential |
| 203 | Tournament tests | no | graphalgs has no parallel code |
| 204 | Degree-sequence realisability | no | graphalgs has no parallel code |
| 205 | Transitive closure | no | petgraph `tred` is sequential |
| 206 | Transitive reduction | no | petgraph `tred` is sequential |

## Memory classification

Rule: TS-25 Memory ([algorithms.md](algorithms.md#ts-25-graph-algorithms)). Source: design Q5 §5.6 ([M-S8Q](../evidence/sprint-8/04-query-algo-design.md)), which classified the allocations in the code at `4ca8972`. The evidence references point at the code at `383d89a` (rmp #150, #152); evidence paths are relative to `src/algo/` unless they name petgraph 0.8.3. Every class-B, B\* and C entry reads the disk projection through accessors and spools its output (TS-25 Projection, Memory).

- **A**: memory does not depend on the graph's size; it is bounded by the call's arguments or by a fixed number of cursors. **A\***: A after the stated streaming rewrite.
- **B**: per-node state, O(N), in memory; the edges are on disk. The entry runs while `c_alg × N`, plus the per-worker state of one worker, fits the cap.
- **B\***: B after the stated rewrite, which removes a structure of O(E) or O(N²).
- **C**: needs memory beyond node state: O(E) mutable state, an in-memory petgraph graph, or a dense N² structure. It reserves the stated bound before computing and fails with 51N72 or 51N73 when the bound does not fit (FR-ALG-004).

`c_alg`, the heap bytes a run adds per projected node, was measured by the memory-closure task (rmp #95) at the default `concurrency` of 4: the heap difference between two seeded random graphs of n = 250 and n = 1 000 (m = n), divided by 750, so that the fixed buffers cancel ([evidence](../evidence/sprint-8/algo-disk-projection-memory.md) §4, which also gives the reservation per node and the entries not measured). It includes per-worker arrays and the output spool's memory.

| ALG | Procedure | c_alg (B/node) | reserved / n at n = 1 000 (B/node) |
|---|---|---|---|
| 001 | `gds.bfs.stream` | 0.0 | 131.1 |
| 002 | `gds.dfs.stream` | 0.0 | 131.1 |
| 003 | `neighbors.at_hop` | 0.0 | 131.1 |
| 003 | `neighbors.by_hop` | 0.2 | 131.1 |
| 004 | `gds.pathExpand.stream` | 0.1 | 131.1 |
| 004 | `gds.pathSubgraphAll.stream` | 73.4 | 131.1 |
| 004 | `gds.pathSubgraphNodes.stream` | 35.5 | 131.1 |
| 006 | `gds.randomWalk.stream` | 0.0 | 540.7 |
| 007 | `gds.dag.topologicalSort.stream` | 32.7 | 131.1 |
| 008 | `graph_util.ancestors` | 1.1 | 131.1 |
| 008 | `graph_util.descendants` | 1.0 | 131.1 |
| 009 | `gds.hasPathConnecting.stream` | 0.0 | 131.1 |
| 011 | `gds.dominatorsSimpleFast.stream` | 9.0 | 131.1 |
| 013 | `gds.unweightedShortestPaths.stream` | 24.0 | 131.1 |
| 014 | `gds.allShortestPaths.dijkstra.stream` | 24.0 | 131.1 |
| 014 | `gds.shortestPath.dijkstra.stream` | 25.0 | 0.0 |
| 015 | `gds.bidirectionalDijkstra.stream` | 50.0 | 131.1 |
| 018 | `gds.shortestPath.astar.stream` | 16.0 | 131.1 |
| 019 | `gds.bellmanFord.stream` | 87.5 | 131.1 |
| 020 | `gds.findNegativeCycle.stream` | 16.0 | 0.0 |
| 021 | `gds.spfa.stream` | 40.0 | 131.1 |
| 023 | `gds.allShortestPaths.delta.stream` | 24.0 | 262.1 |
| 024 | `gds.johnson.stream` | 363.0 | 924.3 |
| 027 | `gds.allShortestPaths.stream` | 416.7 | 901.1 |
| 028 | `gds.allShortestPathsBetweenNodes.stream` | 25.0 | 131.1 |
| 029 | `gds.shortestPath.yens.stream` | 25.0 | 210.1 |
| 030 | `gds.kShortestPath.stream` | 8.0 | 131.1 |
| 032 | `gds.dag.longestPath.stream` | 116.1 | 262.1 |
| 034 | `gds.degree.stream` | 8.0 | 0.0 |
| 035 | `gds.betweenness.stream` | 221.5 | 204.0 |
| 038 | `gds.closeness.stream` | 32.9 | 131.1 |
| 039 | `gds.closeness.harmonic.stream` | 32.9 | 131.1 |
| 040 | `gds.eigenvector.stream` | 56.0 | 0.0 |
| 041 | `katz_centrality.get` | 91.9 | 131.1 |
| 042 | `gds.pageRank.stream` | 61.5 | 0.0 |
| 043 | `gds.pageRank.stream` | 61.5 | 0.0 |
| 044 | `gds.articleRank.stream` | 61.5 | 0.0 |
| 045 | `gds.hits.stream` | 114.4 | 262.1 |
| 059 | `gds.influenceMaximization.celf.stream` | 37.1 | 131.1 |
| 061 | `gds.louvain.stream` | 109.5 | 989.6 |
| 062 | `gds.leiden.stream` | 315.9 | 1005.6 |
| 063 | `gds.labelPropagation.stream` | 110.7 | 262.1 |
| 064 | `gds.sllpa.stream` | 176.0 | 393.2 |
| 065 | `gds.modularityOptimization.stream` | 113.3 | 262.1 |
| 076 | `cugraph.spectral_clustering.get` | 20040.0 | 24593.5 |
| 077 | `cugraph.balanced_cut_clustering.get` | 20040.0 | 24593.5 |
| 078 | `gds.maxkcut.stream` | 109.0 | 262.1 |
| 080 | `gds.kmeans.stream` | 69.0 | 131.1 |
| 081 | `gds.hdbscan.stream` | 304.4 | 262.1 |
| 082 | `gds.conductance.stream` | 16.0 | 131.1 |
| 082 | `gds.modularity.stream` | 16.0 | 131.1 |
| 083 | `gds.wcc.stream` | 55.4 | 131.1 |
| 084 | `gds.connectedComponents.stream` | 51.3 | 131.1 |
| 085 | `gds.scc.stream` | 114.6 | 131.1 |
| 086 | `gds.condensation.stream` | 40.6 | 131.1 |
| 089 | `biconnected_components.get` | 103.4 | 262.1 |
| 090 | `gds.articulationPoints.stream` | 97.8 | 262.1 |
| 091 | `gds.bridges.stream` | 97.8 | 262.1 |
| 093 | `gds.kcore.stream` | 20.1 | 131.1 |
| 105 | `gds.nodeSimilarity.filtered.stream` | 16.2 | 448.2 |
| 105 | `gds.nodeSimilarity.stream` | 41.3 | 475.1 |
| 106 | `gds.knn.filtered.stream` | 618.9 | 456.5 |
| 106 | `gds.knn.stream` | 614.9 | 579.4 |
| 120 | `gds.triangleCount.stream` | 104.4 | 262.1 |
| 120 | `gds.triangles` | 104.5 | 262.1 |
| 121 | `gds.localClusteringCoefficient.stream` | 103.4 | 262.1 |
| 123 | `gds.eccentricity.stream` | 57.2 | 131.1 |
| 128 | `gds.girth.stream` | 15.7 | 131.1 |
| 143 | `gds.laplacianMatrix.stream` | 11550.5 | 9920.9 |
| 147 | `gds.spanningTree.stream` | 55.3 | 262.1 |
| 151 | `gds.countSpanningTrees.stream` | 19968.0 | 24005.1 |
| 153 | `gds.steinerTree.stream` | 65.0 | 262.1 |
| 154 | `gds.prizeSteinerTree.stream` | 200.6 | 262.1 |
| 155 | `gds.maxFlow.stream` | 113.5 | 146.2 |
| 157 | `gds.maxFlow.minCost.stream` | 113.5 | 162.3 |
| 161 | `gds.maximumMatching.stream` | 103.4 | 262.1 |
| 163 | `bipartite_matching.max` | 103.4 | 262.1 |
| 173 | `graph_coloring.color_graph` | 103.4 | 262.1 |
| 174 | `gds.dsaturColoring.stream` | 175.3 | 262.1 |
| 176 | `gds.k1coloring.stream` | 103.4 | 262.1 |
| 177 | `gds.greedyFeedbackArcSet.stream` | 229.2 | 269.1 |
| 178 | `set_cover.greedy` | 0.0 | 131.1 |
| 187 | `tsp.solve` | 0.0 | 131.1 |
| 194 | `gds.isBipartiteUndirected.stream` | 2.0 | 0.0 |
| 203 | `gds.isTournament.stream` | 0.0 | 131.1 |
| 204 | `gds.isDegreeSequenceGraphlike.stream` | 0.0 | 131.1 |

**A: 10 entries (A\*: 5). B: 44. B\*: 24. C: 19.** ALG-004 and ALG-173 are mixed and counted by their main procedure: `gds.pathSubgraphAll` of ALG-004 and the strategy `saturation_largest_first` of ALG-173 are class C (FR-ALG-004).

| ALG | Name | Class | Memory beyond the projection; required change | Evidence |
|---|---|---|---|---|
| 001 | Breadth-first search | B | visited, queue and each node's first candidate, O(N); the candidates of the largest level, 24 bytes for each target of its nodes, held once and reserved before each level (rmp #416); one result row holding the visit list (O(N) value) | `kernels.rs`, `bfs` |
| 002 | Depth-first search | B | visited, stack; one row with the list | `kernels.rs:420-423` |
| 003 | Neighbourhood at hop | B | `known` O(N), levels | `traversal.rs:422-424, 453` |
| 004 | Path expansion and reachable subgraph | B\* / C | `path.expand`: replace edge flags `used: vec![false; m]` by the set of edges on the current path (≤ maxHops); `subgraph_nodes`: B; `subgraph_all`: C, one result row whose relationship list can hold all E edges (MAGE's result shape) plus `taken` O(E); the trail, the edges its nodes follow and the row of `path.expand` grow with each growth reserved (rmp #416); the queue, result and pending `Both` edges at their bounds, the relationships counted first, the lists and the row's encoding reserved at their lengths (rmp #173) | `traversal.rs:766, 815, 900-920` |
| 006 | Random walk | B | walks streamed to the spool; per worker one walk with its row, 160 bytes per node for `walkLength` nodes (rmp #416), and the choices of one step, as many as the largest degree (rmp #159), reserved | `traversal.rs:941-1000` |
| 007 | Topological sort | B | in-degrees and levels O(N), with up to 104 bytes for each level's header and allocation; the targets of the largest level, 8 bytes each, reserved before each level (rmp #416) | `kernels.rs`, `levels` |
| 008 | Ancestors and descendants | B | `seen` O(N); one row with an O(N) list | `traversal.rs:1094-1113` |
| 009 | Reachability test | B | breadth-first search, visit map and queue O(N); petgraph's `has_path_connecting` stacks up to E nodes (rmp #416) | `traversal.rs:1127-1128` |
| 011 | Dominators | B\* | iteration over a breadth-first order, O(N), in place of petgraph's `simple_fast`, whose predecessor sets are O(E) (rmp #416); dominance-frontier lists `Vec<Vec<usize>>` (Σ\|DF\| can exceed N) → pairs `(v, u)` to a sorter keyed `v ‖ u` and deduplicated (`RunCsr`, `Equal::Dedupe`), read back per node | `traversal.rs:1147-1148, 1160-1188` |
| 013 | Unweighted shortest paths | B | `bfs_tree` O(N) per source, sources sequential, rows spooled | `paths.rs:473-541` |
| 014 | Dijkstra | B | `Tree` O(N); the heap, at most two entries per node (rmp #416) | `kernels.rs`, `dijkstra`, `SearchHeap`; `paths.rs:547-590` |
| 015 | Bidirectional Dijkstra | B | two trees and visit arrays O(N); two heaps, each growth reserved first (rmp #416) | `paths.rs:628-632` |
| 018 | A* | B | petgraph `astar`, ported (rmp #416): scores and predecessors O(N), the heap with each growth reserved first; lat/lon read from disk node arrays | `paths.rs:726-740` |
| 019 | Bellman-Ford | B | round arrays O(N) | `paths.rs:769-778` |
| 020 | Negative-cycle detection | B | petgraph `find_negative_cycle`, ported (rmp #417): two arrays O(N) | `paths.rs`, `petgraph_negative_cycle` |
| 021 | SPFA | B | petgraph `spfa` O(N) | `paths.rs:990-991` |
| 023 | Delta-stepping | B | distances O(N); buckets, whose entries are reserved as they grow (rmp #416); a phase's relaxation requests, at most one per row entry of the frontier, each block's vector at its count (rmp #173) | `paths.rs:1031-1035` |
| 024 | Johnson | B\* | collected every source's distance array before the rewrite (n² f64 reserved, `paths.rs:1131-1146` at `4ca8972`) → each block writes its rows to its own spool, spools concatenated in block order (`Sched::map_spooled`) | `paths.rs:1128-1156` |
| 025 | Floyd-Warshall | C | petgraph `floyd_warshall`, ported (rmp #417): one matrix of 8·N² bytes, read in order into the rows | `paths.rs`, `floyd` |
| 026 | Seidel | C | `DMatrix<u64>` k×k: four per component and one more per level of the recursion, as deep as the logarithm of its diameter, each reserved before it is allocated: 8·k²·(4 + levels) B per component of k nodes (rmp #416) | `paths.rs:1261-1267, 1305-1316` |
| 027 | All-pairs shortest distances | B\* | same as 024 (n² f64 reserved before the rewrite, `paths.rs:1346-1362` at `4ca8972`) → `Sched::map_spooled` | `paths.rs:1342-1372` |
| 028 | All shortest paths between nodes | B | Dijkstra tree O(N); predecessors computed per node from incoming edges, kept for the nodes of the current path, each growth reserved; a node on the path is passed over, so a cycle of cost 0 does not extend it (rmp #416) | `paths.rs:1384-1469` |
| 029 | Yen's k shortest paths | B\* | `removed_edges: vec![false; m]` per spur → set of removed edges (at most one per accepted route). The routes accepted, the candidates and the set of routes seen grow with `k`: each route is reserved when it is kept, so a `k` that memory cannot hold fails with 51N72 or 51N73. The spur routes of a round are computed by waves reserved at their bound: 1 MiB, or one route per worker (rmp #416) | `paths.rs`, `yens` |
| 030 | Length of the k-th shortest path | B | petgraph `k_shortest_path`, ported (rmp #175): counter and scores O(N); the heap, at most one entry per row entry of each of a node's first k visits, grows with each growth reserved first | `paths.rs:1723`; petgraph `src/algo/k_shortest_path.rs` (counter `vec![0; node_count]`) |
| 031 | All simple paths | B | visited O(N), DFS stack ≤ N, with the edges each of its nodes follows, each growth reserved (rmp #416); output spooled | `paths.rs:1870-1873` |
| 032 | Longest path in a DAG | B | O(N) arrays | `paths.rs:1939-1940` |
| 034 | Degree centrality | B | values O(N) (8 B/node) | `centrality.rs:263` |
| 035 | Betweenness centrality | B\* | per worker `sigma`, `delta`, `dist`, `settled` O(N) and `preds: Vec<Vec<usize>>` O(E) → recompute predecessors over incoming edges (`dist[v] + c == dist[w]`, v settled before w); proof obligation: bit-identical deltas (outer accumulation order unchanged); per worker the heap of a weighted search, at most two entries per node (rmp #416) | `centrality.rs:332-342, 473-480` |
| 038 | Closeness centrality | B | per-source distance array per worker | `centrality.rs:546-583` |
| 039 | Harmonic centrality | B | same | `centrality.rs:546-565, 585-596` |
| 040 | Eigenvector centrality | B | O(N) state | `pagerank.rs:456-535` |
| 041 | Katz centrality | B | five O(N) arrays; the second array of the order's sort O(N) (rmp #417) | `centrality.rs:618-622` |
| 042 | PageRank | B | `degree`, `prev`, `next`, `values` O(N), with either `semantics` | `pagerank.rs:244-254` |
| 043 | Personalised PageRank | B | as 042 | `pagerank.rs:199-262` |
| 044 | ArticleRank | B | as 042 | `pagerank.rs:191` |
| 045 | HITS | B | `auth`, `hub` O(N) | `centrality.rs:691-692` |
| 059 | Influence maximisation (CELF) | B | `single`, `seen`, the heap and the seed set O(N) | `centrality.rs:833-836, 861` |
| 061 | Louvain | B\* | `Net` O(E) in RAM, uncharged → disk `Net` and disk aggregated levels; partition and totals O(N) | `community.rs:261-298, 352-373, 1034-1070` |
| 062 | Leiden | B\* | as 061; refinement member lists O(N); per worker one row of `Net`, reserved for both (rmp #417) | `community.rs:1089-1159, 1165-1200` |
| 063 | Label propagation | B\* | disk `Net`; with `semantics: "GRAPHALYTICS"` no `Net`, two label arrays O(N); per worker the votes of one node, as many as the largest degree, and the numbering of the result O(N), reserved (rmp #159) | `community.rs:1356, 1507` |
| 064 | SLLPA | B\* | disk `Net`; `memory` n × maxIterations; per worker the labels one node hears, as many as the largest in-degree, reserved (rmp #416) | `community.rs:1570-1584` |
| 065 | Modularity optimisation | B\* | disk `Net` | `community.rs:1329-1330` |
| 076 | Spectral clustering | C | reserves 3·N²·8 + N·e·8 B (dense `DMatrix<f64>` n×n); the reservation of 080 for the k-means on the eigenvectors (rmp #416) | `clustering.rs:1010-1013` |
| 077 | Balanced-cut clustering | C | same function as 076 | `clustering.rs:937-939, 1010-1013` |
| 078 | Approximate maximum k-cut | B\* | disk `Net`; partition and lazy Fiduccia-Mattheyses state O(N) (lock and stale flags, gain key and error bound, target, heap slot and position: `REFINE_NODE_BYTES`, rmp #242), reserved before computing; the moves of a class or of a refinement O(N), reserved (rmp #416) | `community.rs:1810, 2256-2257` at `3bdc291` (rmp #242 changed the code after `383d89a`) |
| 080 | K-means | B | points n×d `f64` + assignment O(N); tables of k rows of d sums and a count: four, and one per worker, as the blocks' sums are folded by waves; all reserved (rmp #416) | `clustering.rs:213, 325-339` |
| 081 | HDBSCAN | B | points n×d, core distances and Prim arrays O(N); time O(N²·d); 288 B per node reserved for the hierarchy, its condensed tree and the clusters (rmp #416) | `clustering.rs:594-602, 705-707` |
| 082 | Partition quality | B | the community of each node and counts per community ≤ N, reserved (rmp #417) | `community.rs:1983-2018` |
| 083 | Weakly connected components | B | `labels`, `next` O(N) | `components.rs:370-374` |
| 084 | Connected components | B | petgraph `UnionFind` O(N) | `components.rs:483-492` |
| 085 | Strongly connected components | B | petgraph `tarjan_scc`, ported (rmp #222), O(N) + component lists O(N) | `components.rs:511-512, 531` |
| 086 | Condensation | B\* | component successor lists `Vec<Vec<usize>>` up to O(E) → component edges deduplicated through a sorter; the longest row lies in the reservation of 085, whose stacks are gone (rmp #416) | `components.rs:553-567` |
| 089 | Biconnected components | C | edge stack O(E) (Hopcroft–Tarjan), 16 B per edge on it, each growth reserved first; a component leaves it for the output spool at once (rmp #417) | `components.rs:597-655, 660` |
| 090 | Articulation points | B\* | `low_link` arrays O(N); its adjacency copy `adj: Vec<Vec<usize>>` O(E) → derived sorted CSR on disk | `components.rs:704-711` |
| 091 | Bridges | B\* | as 090 | `components.rs:826-850` |
| 093 | k-core decomposition | B | `degree`, `core` O(N); 8 B per edge a round removes, reserved at the largest round (rmp #417); the nodes of a round O(N) (rmp #416) | `components.rs:864-871` |
| 105 | Node similarity | B | `admitted` O(N), top-k lists and the pairs of the result O(N·topK), reserved at their number (rmp #416); time up to O(N²) | `similarity.rs:444-578` |
| 106 | K-nearest neighbours | B | lists, their split and its reverse lists O(N·topK); per worker, what the nodes of one block join and the similarities of at most about 65 536 pairs, applied to the lists before the next pairs are compared (rmp #418) | `similarity.rs`, `knn` |
| 107 | Vector similarity functions | A | argument lists only | `functions.rs:171-219` |
| 112 | Adamic-Adar | A\* | two neighbour `BTreeSet`s O(degree) → k-way merge of the sorted `(node, dir, type)` adjacency sub-ranges (each sorted by neighbour); degrees by counting | `functions.rs:373-498` |
| 113 | Common neighbours | A\* | as 112 | same |
| 114 | Preferential attachment | A\* | degrees by counting | same |
| 115 | Resource allocation | A\* | as 112 | same |
| 116 | Same community | A | two property reads | `functions.rs:631-656` |
| 117 | Total neighbours | A\* | as 112 | same |
| 120 | Triangle count and listing | B\* | disk `Simple` + counts O(N); streaming intersections; the counts over the degree-ordered orientation of 121 (rmp #176) | `measures.rs:205-312` |
| 121 | Clustering coefficient | B\* | disk `Simple` + `lcc` O(N); with `semantics: "GRAPHALYTICS"` a second disk `Simple` (both directions); a disk graph of the degree-ordered orientation, ranks and counts O(N), per worker two rows of the orientation (rmp #167) | `measures.rs:330-357, 360-382` |
| 123 | Eccentricity and related measures | B | per-source distances per worker (4·N f64 reserved) | `measures.rs:436-446` |
| 128 | Girth | B | `depth`, `tree` O(N) | `measures.rs:484-485, 540` |
| 143 | Laplacian matrix | C | dense `DMatrix<f64>` n×n: 8·N² B; one row of the result (rmp #416) | `measures.rs:558, 580-583` |
| 147 | Minimum spanning tree | B | Prim arrays O(N); `sorted_out` from derived sorted CSR | `trees.rs:251-267` |
| 149 | k-spanning tree | B | MST + child lists (N − 1 entries) | `trees.rs:366-387` |
| 151 | Number of spanning trees | C | `i64` matrix k×k and a second k×k for the elimination: 24·k² B reserved | `trees.rs:600-603` |
| 153 | Steiner tree | B | `state`, `next` O(N) | `trees.rs:666-667` |
| 154 | Prize-collecting Steiner tree | C | edge list `&[(usize, usize, f64)]` O(E) and the second array of its sort: 64·E B reserved; adjacency lists for the Goemans–Williamson growth; 256·N B reserved for the growth and the pruning (rmp #416) | `trees.rs:886, 1047-1048, 1140-1142` |
| 155 | Maximum flow | C | residual network arcs O(E) mutable (push-relabel), counted first (two per row entry and per distinct source and target) and allocated at that length, reserved by `flow::network` (rmp #174); heights, excesses, search queue and active list O(N) (rmp #242); 16 B per push of the largest round (rmp #417) | `flow.rs:278-301, 587-594` at `3bdc291` (rmp #242 changed the code after `383d89a`) |
| 157 | Minimum-cost flow | C | same network O(E), reserved by `flow::network` (rmp #174) | `flow.rs:442-543` |
| 161 | Maximum and maximal matching | C | petgraph `UnGraph` copy and the labels, mates and queue of the port: 128·(N + 1) + 48·entries B reserved (rmp #417) | `matching.rs:274-314` |
| 163 | Bipartite matching | B\* | disk `Simple` + colour/matched/visited O(N) | `matching.rs:343-419` |
| 169 | Maximal cliques | B\* | disk `Simple`; Bron–Kerbosch sets ≤ max degree per level, reserved at the most that the levels of one search hold together, max_v Σ_{u ∈ N(v)} min(deg u, deg v) entries for each of the three lists of a level; output spooled (rmp #416) | `matching.rs:436-514` |
| 171 | Clique counting | B\* | disk `Simple`; counts of the node being counted and of its block O(ω), rows spooled; per worker the nested candidate lists, max_v Σ_{u ∈ N(v)} min(deg u, deg v) entries, reserved (rmp #416) | `matching.rs:545-559` |
| 173 | Greedy colouring | B\* / C | disk `Simple`, colours O(N); strategy `saturation_largest_first`: C (`distinct: Vec<BTreeSet>` up to O(E)) | `matching.rs:601-818` |
| 174 | DSatur colouring | C | petgraph `dsatur_coloring`, ported (rmp #175): the heap at its number of pushes, n plus the row entries; each node's distinct neighbour colours, at most its degree, Σ ≤ O(E); reserved before they are filled | petgraph 0.8.3 `src/algo/coloring.rs:71-74` |
| 176 | K-1 colouring | B\* | disk undirected `Simple` + colours and their sizes O(N); per worker the flags of the colours around a node (rmp #416) | `matching.rs:870-930` |
| 177 | Greedy feedback arc set | C | edge list and degree buckets of the port: n·128 + m·96 B reserved | `matching.rs:959-980` |
| 178 | Set cover | A | argument lists: 48 B per pair for the lists and 272 B for the sets, reserved (rmp #416) | `matching.rs:1004-1030` |
| 180 | Cycle detection | C | non-tree edge set and pair map O(E), reserved at 128 B per edge and 128 B per node before the search, whose frames reserve their growth (rmp #416); at most 63 fundamental cycles, reserved; the cycles of a combination leave for the output at once (rmp #417) | `cycles.rs` `cycles` |
| 181 | Simple-cycle enumeration | B\* | successor copy `succ` O(E) → derived sorted CSR; `blocked`, `is_pred` O(N); the row of the longest circuit reserved (rmp #416) | `cycles.rs:299-320` |
| 187 | Travelling salesman | A | k×k distances, k = number of argument points: 8·k² B; `2_approx`'s and `1.5_approx`'s spanning tree 24·k² B; `1.5_approx`'s matching of the q odd points 41·q² B (rmp #417) | `cycles.rs:375-392, 428-429` |
| 188 | Vehicle routing | C | n×n distances over all projected nodes (8 B per pair), the savings list (24 B per unordered pair) and its sort scratch: 32·N² + 160·N B (rmp #95, #416) | `cycles.rs` `vrp`, `savings` |
| 189 | Graph isomorphism | C | petgraph `DiGraph`/`UnGraph` copies of both graphs O(N + E), and 128 B per node for the search (rmp #417) | `structure.rs:176-226` |
| 190 | Subgraph isomorphism | C | same | same |
| 194 | Bipartiteness | B | colours O(N) | `structure.rs:250-281, 284` |
| 203 | Tournament tests | B\* | edge multiset `counted` O(E) → sorter of `(min, max, dir)`; scores O(N) | `structure.rs:150-175, 305-366` |
| 204 | Degree-sequence realisability | A | argument list (16 B per degree) | `structure.rs:368-406` |
| 205 | Transitive closure | C | flat adjacency rows of the reduction and of the closure, up to N² entries, each growth reserved first (rmp #417) | `structure.rs:434-438` |
| 206 | Transitive reduction | C | same | same |

## Signatures

Rules (TS-25 Names and signatures):

- **GDS rows** reproduce GDS 2026.09.0 as it reports itself: names, modes and yield columns from `CALL gds.list()`; keys and defaults from the `configuration` column of a `.stats`, `.write` or `.mutate` run; required keys from GDS's "mandatory configuration parameter" errors; optional keys without a default from runs that GDS accepted, drawn from the optional keys of GDS's configuration interfaces (rmp #62). GDS's `graphName` argument is dropped; `configuration = {} :: MAP` is the one parameter. Types are GDS's; `MAP` is a GQL `RECORD`. Node columns of type `INTEGER` hold the element identifier ([TS-07](storage.md#ts-07-element-identifiers)).
- **MAGE rows** reproduce MAGE @ `c72636014a8b` (`mgp::Parameter`, `proc_add_arg`, `proc_add_opt_arg`, `@mgp.read_proc`); positional parameters, then `configuration :: RECORD = {}` for the common keys; no write mode (FR-ALG-003).
- **Derived rows** take `configuration = {} :: MAP`; keys are the arguments of the petgraph or graphalgs function, in camelCase.
- **Common keys**, accepted by every procedure and not repeated below: `nodeLabels` (`["*"]`), `relationshipTypes` (`["*"]`), `concurrency` (4), `readConcurrency` (4), `orientation` (`"NATURAL"`; fixed to `"UNDIRECTED"` on the entries marked U, except ALG-121 with `semantics: "GRAPHALYTICS"`). Entries marked R also take `randomSeed` (0). Entries marked U are defined only for undirected graphs: GDS 2026.09.0 rejects a directed projection for ALG-062, 090, 091, 093, 120, 121, 147, 149, 154 and 171 (measured, rmp #62); graphalgs `seidel` takes an "undirected, connected" graph (`seidel.rs:11`, ALG-026); the inventory names ALG-084 "undirected"; MAGE builds an undirected view for ALG-089, 163 and 180 (`kUndirectedGraph`, `biconnected_components_module.cpp:32`, `bipartite_matching_module.cpp:20`, `cycles_module.cpp:26`) and for ALG-173 (`python/graph_coloring.py:157-158`); petgraph treats the graph as undirected for ALG-161 (`matching.rs:190, 324`), ALG-169 (`maximal_cliques.rs:64`), ALG-174 (`coloring.rs:13`) and ALG-194 (`mod.rs:540`). Accepted with no effect: `jobId`, `logProgress`, `sudo`, `writeConcurrency`, `writeToResultStore`, and the keys marked "no effect".
- **Functions** (ALG-107, ALG-112 to ALG-117) take only the parameters shown; the common keys do not apply to them (TS-25 Orientation). GDS's functions return a bare value; `run_algorithm` returns it in one column: `similarity` for ALG-107 (`distance` for `euclideanDistance`), `score` for ALG-112 to ALG-117 (rmp #65 FINDING 550; `src/algo/functions.rs:61-139`).
- **Domains.** A domain after a default (for example "0.01 to 1") is GDS's; a value outside it fails with 22N11, as GDS rejects it (rmp #71 pass B, test `parameter_domains_as_gds`).
- **Arguments.** A key that the entry does not have, a value of another type, a value outside its domain, a node that the graph does not hold, and a label, relationship type or property name that the database does not know (unless it is the default) fail (22N11, or 22G03 for a type); no wrong value is replaced by another. A key set to null counts as absent. GDS 2026.09.0 also refuses unknown names (measured, rmp #480; tests `src/algo/tests_arguments.rs`).
- **Weights without a value** (rmp #483). A missing, NaN or non-numeric weight, capacity or cost fails with 22N11 wherever a path, a tree or a flow would have to add or compare it (014 to 032, 035, 123, 147, 149, 153 to 155, 157), and so does a weight of `-Infinity`; the entry notes state the others.
- **Empty projection** (tested on 51 entries). No row from 006, 007, 013, 024 to 027, 032, 034, 035, 038 to 040, 042, 044, 045, 059, 061 to 065, 078, 083 to 086, 089 to 091, 093, 105, 120, 121, 123, 143, 161, 169, 171, 173, 174, 176, 177, 180, 181, 194, 205, 206; one row from 128 (`Infinity`), 163 (0) and 203 (`true, true`) (`tests_trace_a::edge_cases_and_errors`, `tests_trace_c::errors_of_the_pass_c_entries`, the `nil` cases of `src/algo/testdata/expected/trace_b.json` and `trace_c.json`). ALG-169 yields no clique, as NetworkX `find_cliques` (`clique.py:250-251`), not petgraph's empty clique (rmp #71 finding C1). The other entries are not tested on an empty projection.
- **Write modes.** "—" means the entry has no write mode. A node-property write needs `writeProperty`; a relationship write needs `writeRelationshipType`.

Shorthands for repeated column lists, verbatim from `gds.list()`:

- **PathRows**: `(index :: INTEGER, sourceNode :: INTEGER, targetNode :: INTEGER, totalCost :: FLOAT, nodeIds :: LIST<INTEGER>, costs :: LIST<FLOAT>, path :: PATH)`.
- **PathWrite**: `(preProcessingMillis :: INTEGER, computeMillis :: INTEGER, postProcessingMillis :: INTEGER, writeMillis :: INTEGER, relationshipsWritten :: INTEGER, configuration :: MAP)`; keys `writeRelationshipType` (required), `writeNodeIds` (false), `writeCosts` (false).
- **Score**: `(nodeId :: INTEGER, score :: FLOAT)`.
- **CentralityWrite**: `(nodePropertiesWritten :: INTEGER, preProcessingMillis :: INTEGER, computeMillis :: INTEGER, postProcessingMillis :: INTEGER, writeMillis :: INTEGER, centralityDistribution :: MAP, configuration :: MAP)`.
- **RankWrite**: `(ranIterations :: INTEGER, didConverge :: BOOLEAN, centralityDistribution :: MAP, preProcessingMillis :: INTEGER, computeMillis :: INTEGER, postProcessingMillis :: INTEGER, writeMillis :: INTEGER, nodePropertiesWritten :: INTEGER, configuration :: MAP)`.
- **ComponentWrite**: `(componentCount :: INTEGER, componentDistribution :: MAP, preProcessingMillis :: INTEGER, computeMillis :: INTEGER, postProcessingMillis :: INTEGER, writeMillis :: INTEGER, nodePropertiesWritten :: INTEGER, configuration :: MAP)`.
- **NodeWrite** (derived entries): `(nodePropertiesWritten :: INTEGER, configuration :: MAP)`. **RelWrite**: `(relationshipsWritten :: INTEGER, configuration :: MAP)`. **EdgePropWrite**: `(relationshipPropertiesWritten :: INTEGER, configuration :: MAP)`.

| ALG | Procedures | Required keys | Optional keys (default) | Stream yields | Write mode |
|---|---|---|---|---|---|
| 001 | `gds.bfs.stream` | `sourceNode` | `targetNodes` (`[]`), `maxDepth` (-1) | `(sourceNode :: INTEGER, nodeIds :: LIST<INTEGER>, path :: PATH)` | — |
| 002 | `gds.dfs.stream` | `sourceNode` | `targetNodes` (`[]`), `maxDepth` (-1) | as 001 | — |
| 003 | `neighbors.at_hop`, `neighbors.by_hop` | `node :: NODE`, `rel_type :: LIST<STRING>`, `distance :: INTEGER` | — | `at_hop`: `(nodes :: NODE)`; `by_hop`: `(nodes :: LIST<NODE>)` | — |
| 004 | `gds.pathExpand.stream`; `gds.pathSubgraphNodes.stream`; `gds.pathSubgraphAll.stream` | `pathExpand`: `start`, `relationships`, `labels`, `minHops`, `maxHops`; the others: `startNode` | the others: `minHops` (0), `maxHops` (unbounded), `relationshipFilter` (`[]`), `labelFilter` (`[]`), `filterStartNode` (true), `beginSequenceAtStart` (true), `bfs` (false) | `(result :: PATH)`; `(nodes :: NODE)`; `(nodes :: LIST<NODE>, rels :: LIST<RELATIONSHIP>)` | — |
| 006 R | `gds.randomWalk.stream` | — | `sourceNodes` (`[]`), `walkLength` (80), `walksPerNode` (10), `returnFactor` (1.0), `inOutFactor` (1.0), `relationshipWeightProperty`, `walkBufferSize` (1000, no effect) | `(nodeIds :: LIST<INTEGER>, path :: PATH)` | — |
| 007 | `gds.dag.topologicalSort.stream` | — | `computeMaxDistanceFromSource` (false) | `(nodeId :: INTEGER, maxDistanceFromSource :: FLOAT)` | — |
| 008 | `graph_util.ancestors`, `graph_util.descendants` | `node :: NODE` | — | `(ancestors :: LIST<NODE>)`; `(descendants :: LIST<NODE>)` | — |
| 009 | `gds.hasPathConnecting.stream` | `sourceNode`, `targetNode` | — | `(sourceNode :: INTEGER, targetNode :: INTEGER, connected :: BOOLEAN)` | — |
| 011 | `gds.dominatorsSimpleFast.stream`, `.write` | `sourceNode` (the root) | — | `(nodeId :: INTEGER, immediateDominator :: INTEGER, dominanceFrontier :: LIST<INTEGER>)` | `writeProperty` ← `immediateDominator`; NodeWrite |
| 013 | `gds.unweightedShortestPaths.stream`, `.write` | — | `sourceNode`, `targetNode` (both: one pair; one of them: single source or target; neither: all pairs) | PathRows | PathWrite |
| 014 | `gds.shortestPath.dijkstra.stream`, `.write`; `gds.allShortestPaths.dijkstra.stream`, `.write` | `sourceNode`; single-pair form also `targetNode` or `targetNodes` | `relationshipWeightProperty` | PathRows | PathWrite |
| 015 | `gds.bidirectionalDijkstra.stream`, `.write` | `sourceNode`, `targetNode` | `relationshipWeightProperty` | PathRows | PathWrite |
| 018 | `gds.shortestPath.astar.stream`, `.write` | `sourceNode`, `targetNode`, `latitudeProperty`, `longitudeProperty` | `relationshipWeightProperty` | PathRows | PathWrite |
| 019 | `gds.bellmanFord.stream`, `.write` | `sourceNode` | `relationshipWeightProperty`; write: `writeNegativeCycles` (false) | `(index :: INTEGER, sourceNode :: INTEGER, targetNode :: INTEGER, totalCost :: FLOAT, nodeIds :: LIST<INTEGER>, costs :: LIST<FLOAT>, route :: PATH, isNegativeCycle :: BOOLEAN)` | keys as PathWrite; `(preProcessingMillis :: INTEGER, computeMillis :: INTEGER, writeMillis :: INTEGER, postProcessingMillis :: INTEGER, relationshipsWritten :: INTEGER, containsNegativeCycle :: BOOLEAN, configuration :: MAP)` |
| 020 | `gds.findNegativeCycle.stream` | `sourceNode` | `relationshipWeightProperty` | `(nodeIds :: LIST<INTEGER>, path :: PATH)`, no row without a negative cycle | — |
| 021 | `gds.spfa.stream`, `.write` | `sourceNode` | `relationshipWeightProperty` | PathRows | PathWrite |
| 023 | `gds.allShortestPaths.delta.stream`, `.write` | `sourceNode` | `delta` (2.0), `relationshipWeightProperty` | PathRows | PathWrite |
| 024 | `gds.johnson.stream` | — | `relationshipWeightProperty` | `(sourceNodeId :: INTEGER, targetNodeId :: INTEGER, distance :: FLOAT)` | — |
| 025 | `gds.floydWarshall.stream` | — | `relationshipWeightProperty` | as 024 | — |
| 026 U | `gds.seidel.stream` | — | — | as 024; pairs in different components have no row | — |
| 027 | `gds.allShortestPaths.stream` | — | `relationshipWeightProperty` | `(sourceNodeId :: INTEGER, targetNodeId :: INTEGER, distance :: FLOAT)` | — |
| 028 | `gds.allShortestPathsBetweenNodes.stream`, `.write` | `sourceNode`, `targetNode` | `relationshipWeightProperty` | PathRows | PathWrite |
| 029 | `gds.shortestPath.yens.stream`, `.write` | `sourceNode`, `targetNode`, `k` | `relationshipWeightProperty` | PathRows | PathWrite |
| 030 | `gds.kShortestPath.stream`, `.write` | `sourceNode`, `k` | `targetNode`, `relationshipWeightProperty` | `(nodeId :: INTEGER, cost :: FLOAT)` | NodeWrite |
| 031 | `algo.all_simple_paths` | `start_node :: NODE`, `end_node :: NODE`, `relationship_types :: LIST<STRING>`, `max_length :: INTEGER` | — | `(path :: PATH)` | — |
| 032 | `gds.dag.longestPath.stream` | — | `relationshipWeightProperty` | PathRows | — |
| 034 | `gds.degree.stream`, `.write` | — | `relationshipWeightProperty`; `orientation` is GDS's own key here | Score | CentralityWrite |
| 035 | `gds.betweenness.stream`, `.write` | — | `samplingSize` (all nodes), `samplingSeed` (0), `relationshipWeightProperty` | Score | CentralityWrite |
| 038 | `gds.closeness.stream`, `.write` | — | `useWassermanFaust` (false) | Score | CentralityWrite |
| 039 | `gds.closeness.harmonic.stream`, `.write` | — | — | Score | CentralityWrite |
| 040 | `gds.eigenvector.stream`, `.write` | — | `maxIterations` (20), `tolerance` (1.0E-7), `sourceNodes` (`[]`), `scaler` (`"NONE"`), `relationshipWeightProperty` | Score | RankWrite |
| 041 | `katz_centrality.get` | — | `alpha :: FLOAT` (0.2), `epsilon :: FLOAT` (0.01) | `(node :: NODE, rank :: FLOAT)` | — |
| 042 | `gds.pageRank.stream`, `.write` | — | as 040, and `dampingFactor` (0.85), `semantics` (`"GDS"`; `"GRAPHALYTICS"`, Entry notes) | Score | RankWrite |
| 043 | `gds.pageRank.stream`, `.write` (the procedures of ALG-042, FR-ALG-007) | — | as 042; a non-empty `sourceNodes` makes the run personalised | Score | RankWrite |
| 044 | `gds.articleRank.stream`, `.write` | — | as 040, and `dampingFactor` (0.85) | Score | RankWrite |
| 045 | `gds.hits.stream`, `.write` | — | `hitsIterations` (20), `authProperty` (`"auth"`; no whitespace), `hubProperty` (`"hub"`; no whitespace), `relationshipWeightProperty`, `partitioning` (`"AUTO"`; `"RANGE"`, `"DEGREE"` or `"AUTO"`; no effect), `mutateProperty` (no effect) | `(nodeId :: INTEGER, values :: MAP)` | writes `authProperty` and `hubProperty`; `(ranIterations :: INTEGER, didConverge :: BOOLEAN, preProcessingMillis :: INTEGER, computeMillis :: INTEGER, writeMillis :: INTEGER, nodePropertiesWritten :: INTEGER, configuration :: MAP)` |
| 059 R | `gds.influenceMaximization.celf.stream`, `.write` | `seedSetSize` | `monteCarloSimulations` (100), `propagationProbability` (0.1; 0.01 to 1) | `(nodeId :: INTEGER, spread :: FLOAT)` | `(writeMillis :: INTEGER, nodePropertiesWritten :: INTEGER, computeMillis :: INTEGER, totalSpread :: FLOAT, nodeCount :: INTEGER, configuration :: MAP)` |
| 061 | `gds.louvain.stream`, `.write` | — | `maxIterations` (10), `maxLevels` (10), `tolerance` (1.0E-4), `includeIntermediateCommunities` (false; not with `consecutiveIds` true), `seedProperty` (null), `consecutiveIds` (false), `minCommunitySize`, `forceSeedOptimization` (false, no effect), `relationshipWeightProperty` | `(nodeId :: INTEGER, intermediateCommunityIds :: LIST<INTEGER>, communityId :: INTEGER)` | `(modularity :: FLOAT, modularities :: LIST<FLOAT>, ranLevels :: INTEGER, communityCount :: INTEGER, communityDistribution :: MAP, preProcessingMillis :: INTEGER, computeMillis :: INTEGER, postProcessingMillis :: INTEGER, writeMillis :: INTEGER, nodePropertiesWritten :: INTEGER, configuration :: MAP)` |
| 062 U R | `gds.leiden.stream`, `.write` | — | `maxLevels` (10), `gamma` (1.0), `theta` (0.01), `tolerance` (1.0E-4), `includeIntermediateCommunities` (false; not with `consecutiveIds` true), `seedProperty` (null), `consecutiveIds` (false), `minCommunitySize`, `forceSeedOptimization` (false, no effect), `relationshipWeightProperty` | as 061 | `(ranLevels :: INTEGER, didConverge :: BOOLEAN, nodeCount :: INTEGER, communityCount :: INTEGER, preProcessingMillis :: INTEGER, computeMillis :: INTEGER, postProcessingMillis :: INTEGER, writeMillis :: INTEGER, nodePropertiesWritten :: INTEGER, communityDistribution :: MAP, modularities :: LIST<FLOAT>, modularity :: FLOAT, configuration :: MAP)` |
| 063 | `gds.labelPropagation.stream`, `.write` | — | `maxIterations` (10), `nodeWeightProperty` (null), `seedProperty` (null), `consecutiveIds` (false), `minCommunitySize`, `forceSeedOptimization` (false, no effect), `relationshipWeightProperty`, `semantics` (`"GDS"`; `"GRAPHALYTICS"`, Entry notes) | `(nodeId :: INTEGER, communityId :: INTEGER)` | `(ranIterations :: INTEGER, didConverge :: BOOLEAN, communityCount :: INTEGER, communityDistribution :: MAP, preProcessingMillis :: INTEGER, computeMillis :: INTEGER, postProcessingMillis :: INTEGER, writeMillis :: INTEGER, nodePropertiesWritten :: INTEGER, configuration :: MAP)` |
| 064 R | `gds.sllpa.stream`, `.write` | `maxIterations` | `minAssociationStrength` (0.2), `partitioning` (`"RANGE"`; `"RANGE"`, `"DEGREE"` or `"AUTO"`; no effect), `mutateProperty` (no effect) | `(nodeId :: INTEGER, values :: MAP)` | `writeProperty` (GDS's default `""` fails); `(ranIterations :: INTEGER, didConverge :: BOOLEAN, preProcessingMillis :: INTEGER, computeMillis :: INTEGER, writeMillis :: INTEGER, nodePropertiesWritten :: INTEGER, configuration :: MAP)` |
| 065 | `gds.modularityOptimization.stream`, `.write` | — | `maxIterations` (10), `tolerance` (1.0E-4), `seedProperty` (null), `consecutiveIds` (false), `minCommunitySize`, `forceSeedOptimization` (false, no effect), `batchSize` (10000, no effect), `relationshipWeightProperty` | `(nodeId :: INTEGER, communityId :: INTEGER)` | `(preProcessingMillis :: INTEGER, computeMillis :: INTEGER, postProcessingMillis :: INTEGER, writeMillis :: INTEGER, nodes :: INTEGER, didConverge :: BOOLEAN, ranIterations :: INTEGER, modularity :: FLOAT, communityCount :: INTEGER, communityDistribution :: MAP, configuration :: MAP)` |
| 076 R | `cugraph.spectral_clustering.get` | `num_clusters :: INTEGER` | `num_eigenvectors :: INTEGER` (2), `ev_tolerance :: FLOAT` (0.00001, no effect), `ev_max_iter :: INTEGER` (100, no effect), `kmean_tolerance :: FLOAT` (0.00001), `kmean_max_iter :: INTEGER` (20), `weight_property :: STRING` (`"weight"`) | `(node :: NODE, cluster :: INTEGER)` | — |
| 077 R | `cugraph.balanced_cut_clustering.get` | as 076 | as 076, except `kmean_max_iter` (100) | as 076 | — |
| 078 R | `gds.maxkcut.stream` | — | `k` (2; at most 127), `iterations` (8), `vnsMaxNeighborhoodOrder` (0), `minCommunitySize`, `relationshipWeightProperty` | `(nodeId :: INTEGER, communityId :: INTEGER)` | — |
| 080 R | `gds.kmeans.stream`, `.write` | `nodeProperty` | `k` (10), `maxIterations` (10), `deltaThreshold` (0.05), `numberOfRestarts` (1), `initialSampler` (`"UNIFORM"`), `seedCentroids` (`[]`), `computeSilhouette` (false) | `(nodeId :: INTEGER, communityId :: INTEGER, distanceFromCentroid :: FLOAT, silhouette :: FLOAT)` | `(preProcessingMillis :: INTEGER, computeMillis :: INTEGER, postProcessingMillis :: INTEGER, writeMillis :: INTEGER, nodePropertiesWritten :: INTEGER, communityDistribution :: MAP, centroids :: LIST<LIST<FLOAT>>, averageDistanceToCentroid :: FLOAT, averageSilhouette :: FLOAT, configuration :: MAP)` |
| 081 | `gds.hdbscan.stream`, `.write` | `nodeProperty` | `minClusterSize` (5), `samples` (10), `leafSize` (1, no effect) | `(nodeId :: INTEGER, label :: INTEGER)` | `(nodeCount :: INTEGER, numberOfClusters :: INTEGER, numberOfNoisePoints :: INTEGER, writeMillis :: INTEGER, nodePropertiesWritten :: INTEGER, preProcessingMillis :: INTEGER, computeMillis :: INTEGER, postProcessingMillis :: INTEGER, configuration :: MAP)` |
| 082 | `gds.modularity.stream`; `gds.conductance.stream` | `communityProperty` | `relationshipWeightProperty` | `(communityId :: INTEGER, modularity :: FLOAT)`; `(community :: INTEGER, conductance :: FLOAT)` | — |
| 083 | `gds.wcc.stream`, `.write` | — | `seedProperty` (null), `threshold` (0.0; needs `relationshipWeightProperty`), `consecutiveIds` (false), `forceSeedOptimization` (false, no effect), `relationshipWeightProperty` | `(nodeId :: INTEGER, componentId :: INTEGER)` | ComponentWrite |
| 084 U | `gds.connectedComponents.stream`, `.write` | — | — | `(nodeId :: INTEGER, componentId :: INTEGER)` | NodeWrite |
| 085 | `gds.scc.stream`, `.write` | — | `consecutiveIds` (false) | `(nodeId :: INTEGER, componentId :: INTEGER)` | ComponentWrite |
| 086 | `gds.condensation.stream`, `.write` | — | — | `(componentId :: INTEGER, nodeIds :: LIST<INTEGER>, successorComponentIds :: LIST<INTEGER>)` | `writeProperty` ← `componentId`; NodeWrite |
| 089 U | `biconnected_components.get` | — | — | `(bcc_id :: INTEGER, node_from :: NODE, node_to :: NODE)` | — |
| 090 U | `gds.articulationPoints.stream`, `.write` | — | — | `(nodeId :: INTEGER, resultingComponents :: MAP)` | `(articulationPointCount :: INTEGER, nodePropertiesWritten :: INTEGER, writeMillis :: INTEGER, computeMillis :: INTEGER, configuration :: MAP)` |
| 091 U | `gds.bridges.stream` | — | — | `(from :: INTEGER, to :: INTEGER, remainingSizes :: LIST<INTEGER>)` | — |
| 093 U | `gds.kcore.stream`, `.write` | — | — | `(nodeId :: INTEGER, coreValue :: INTEGER)` | `(nodePropertiesWritten :: INTEGER, degeneracy :: INTEGER, preProcessingMillis :: INTEGER, computeMillis :: INTEGER, postProcessingMillis :: INTEGER, writeMillis :: INTEGER, configuration :: MAP)` |
| 105 | `gds.nodeSimilarity.stream`, `.write`; `gds.nodeSimilarity.filtered.stream`, `.write` | — | `topK` (10), `bottomK` (10), `topN` (0), `bottomN` (0), `similarityCutoff` (1.0E-42; 0 to 1), `degreeCutoff` (1), `upperDegreeCutoff` (2147483647), `similarityMetric` (`"JACCARD"`), `useComponents` (false), `relationshipWeightProperty`; filtered: `sourceNodeFilter`, `targetNodeFilter` (no filter) | `(node1 :: INTEGER, node2 :: INTEGER, similarity :: FLOAT)` | `writeRelationshipType`, `writeProperty`; `(preProcessingMillis :: INTEGER, computeMillis :: INTEGER, writeMillis :: INTEGER, postProcessingMillis :: INTEGER, nodesCompared :: INTEGER, relationshipsWritten :: INTEGER, similarityDistribution :: MAP, configuration :: MAP)` |
| 106 R | `gds.knn.stream`, `.write`; `gds.knn.filtered.stream`, `.write` | `nodeProperties` | `topK` (10), `sampleRate` (0.5; above 0, at most 1), `deltaThreshold` (0.001), `maxIterations` (100), `randomJoins` (10), `initialSampler` (`"UNIFORM"`), `perturbationRate` (0.0), `similarityCutoff` (0.0); filtered: `sourceNodeFilter`, `targetNodeFilter` (no filter), `seedTargetNodes` (false, no effect) | `(node1 :: INTEGER, node2 :: INTEGER, similarity :: FLOAT)` | `writeRelationshipType`, `writeProperty`; `(preProcessingMillis :: INTEGER, computeMillis :: INTEGER, writeMillis :: INTEGER, postProcessingMillis :: INTEGER, nodesCompared :: INTEGER, relationshipsWritten :: INTEGER, didConverge :: BOOLEAN, ranIterations :: INTEGER, nodePairsConsidered :: INTEGER, similarityDistribution :: MAP, configuration :: MAP)` |
| 107 | functions `gds.similarity.cosine`, `.euclidean`, `.euclideanDistance`, `.jaccard`, `.overlap`, `.pearson` | `vector1 :: LIST<INTEGER \| FLOAT>`, `vector2 :: LIST<INTEGER \| FLOAT>` | — | `:: FLOAT` | — |
| 112 | function `gds.linkprediction.adamicAdar` | `node1 :: NODE`, `node2 :: NODE` | `config = {} :: MAP`: `relationshipQuery` (all types), `direction` (`"BOTH"`) | `:: FLOAT` | — |
| 113 | function `gds.linkprediction.commonNeighbors` | as 112 | as 112 | `:: FLOAT` | — |
| 114 | function `gds.linkprediction.preferentialAttachment` | as 112 | as 112 | `:: FLOAT` | — |
| 115 | function `gds.linkprediction.resourceAllocation` | as 112 | as 112 | `:: FLOAT` | — |
| 116 | function `gds.linkprediction.sameCommunity` | `node1 :: NODE`, `node2 :: NODE` | `communityProperty = "community" :: STRING` | `:: FLOAT` | — |
| 117 | function `gds.linkprediction.totalNeighbors` | as 112 | as 112 | `:: FLOAT` | — |
| 120 U | `gds.triangleCount.stream`, `.write`; `gds.triangles` | — | `maxDegree` (9223372036854775807), `labelFilter` (`[]`; a non-empty list fails with 22N11, rmp #67 FINDING 558; GDS's behaviour not measured) | `(nodeId :: INTEGER, triangleCount :: INTEGER)`; `gds.triangles`: `(nodeA :: INTEGER, nodeB :: INTEGER, nodeC :: INTEGER)` | `(globalTriangleCount :: INTEGER, nodeCount :: INTEGER, preProcessingMillis :: INTEGER, computeMillis :: INTEGER, writeMillis :: INTEGER, nodePropertiesWritten :: INTEGER, configuration :: MAP, postProcessingMillis :: INTEGER)` |
| 121 U | `gds.localClusteringCoefficient.stream`, `.write` | — | `triangleCountProperty` (null), `forceSeedOptimization` (false, no effect), `semantics` (`"GDS"`; `"GRAPHALYTICS"`, not U, Entry notes) | `(nodeId :: INTEGER, localClusteringCoefficient :: FLOAT)` | `(averageClusteringCoefficient :: FLOAT, nodeCount :: INTEGER, preProcessingMillis :: INTEGER, computeMillis :: INTEGER, writeMillis :: INTEGER, nodePropertiesWritten :: INTEGER, configuration :: MAP, postProcessingMillis :: INTEGER)` |
| 123 | `gds.eccentricity.stream`, `.write` | — | `relationshipWeightProperty` (selects the `weighted_` forms) | `(nodeId :: INTEGER, eccentricity :: FLOAT)`; unreachable nodes give `Infinity` | `(nodePropertiesWritten :: INTEGER, diameter :: FLOAT, radius :: FLOAT, configuration :: MAP)` |
| 128 | `gds.girth.stream` | — | — | `(girth :: FLOAT)`; `Infinity` without a cycle | — |
| 143 | `gds.laplacianMatrix.stream` | — | `relationshipWeightProperty` | `(nodeId :: INTEGER, values :: LIST<FLOAT>)`, rows and columns in ascending node identifier | — |
| 147 U | `gds.spanningTree.stream`, `.write` | `sourceNode` | `objective` (`"minimum"`; or `"maximum"`), `relationshipWeightProperty` | `(nodeId :: INTEGER, parentId :: INTEGER, weight :: FLOAT)` | `writeRelationshipType`, `writeProperty`; `(preProcessingMillis :: INTEGER, computeMillis :: INTEGER, writeMillis :: INTEGER, effectiveNodeCount :: INTEGER, relationshipsWritten :: INTEGER, totalWeight :: FLOAT, configuration :: MAP)` |
| 149 U | `gds.kSpanningTree.write` (no stream mode) | `sourceNode`, `k`, `writeProperty` | `objective` (`"minimum"`; or `"maximum"`), `relationshipWeightProperty` | — | `(preProcessingMillis :: INTEGER, computeMillis :: INTEGER, writeMillis :: INTEGER, postProcessingMillis :: INTEGER, effectiveNodeCount :: INTEGER, configuration :: MAP)` |
| 151 | `gds.countSpanningTrees.stream` | `rootNode` unless `orientation` is `"UNDIRECTED"` | — | `(count :: INTEGER)`; a count above the `INTEGER` range fails with 22003 | — |
| 153 | `gds.steinerTree.stream`, `.write` | `sourceNode` | `targetNodes` (`[]`), `delta` (2.0, no effect), `applyRerouting` (false), `relationshipWeightProperty` | `(nodeId :: INTEGER, parentId :: INTEGER, weight :: FLOAT)` | `writeRelationshipType`, `writeProperty`; `(preProcessingMillis :: INTEGER, computeMillis :: INTEGER, writeMillis :: INTEGER, effectiveNodeCount :: INTEGER, effectiveTargetNodesCount :: INTEGER, totalWeight :: FLOAT, relationshipsWritten :: INTEGER, configuration :: MAP)` |
| 154 U | `gds.prizeSteinerTree.stream`, `.write` | `prizeProperty` | `relationshipWeightProperty` | `(nodeId :: INTEGER, parentId :: INTEGER, weight :: FLOAT)` | `writeRelationshipType`, `writeProperty`; `(preProcessingMillis :: INTEGER, computeMillis :: INTEGER, writeMillis :: INTEGER, effectiveNodeCount :: INTEGER, totalWeight :: FLOAT, sumOfPrizes :: FLOAT, relationshipsWritten :: INTEGER, configuration :: MAP)` |
| 155 | `gds.maxFlow.stream`, `.write` | `sourceNodes`, `targetNodes` | `capacityProperty` (absent: total flow 0, measured) | `(source :: INTEGER, target :: INTEGER, flow :: FLOAT)` | `writeRelationshipType`, `writeProperty`; `(preProcessingMillis :: INTEGER, computeMillis :: INTEGER, writeMillis :: INTEGER, relationshipsWritten :: INTEGER, totalFlow :: FLOAT, configuration :: MAP)` |
| 157 | `gds.maxFlow.minCost.stream`, `.write` | `sourceNodes`, `targetNodes` | `capacityProperty`, `costProperty`, `alpha` (6, no effect) | `(source :: INTEGER, target :: INTEGER, flow :: FLOAT)` | `writeRelationshipType`, `writeProperty`; `(preProcessingMillis :: INTEGER, computeMillis :: INTEGER, writeMillis :: INTEGER, relationshipsWritten :: INTEGER, totalFlow :: FLOAT, totalCost :: FLOAT, configuration :: MAP)` |
| 161 U | `gds.maximumMatching.stream`, `.write` | — | `greedy` (false: maximum matching; true: petgraph `greedy_matching`) | `(node1 :: INTEGER, node2 :: INTEGER)` | RelWrite |
| 163 U | `bipartite_matching.max` | — | — | `(maximum_bipartite_matching :: INTEGER)` | — |
| 169 U | `gds.maximalCliques.stream` | — | — | `(cliqueId :: INTEGER, nodeIds :: LIST<INTEGER>)` | — |
| 171 U | `gds.cliqueCounting.stream`, `.write` | — | — | `(nodeId :: INTEGER, counts :: LIST<INTEGER>)` | `(preProcessingMillis :: INTEGER, computeMillis :: INTEGER, writeMillis :: INTEGER, nodePropertiesWritten :: INTEGER, globalCount :: LIST<INTEGER>, configuration :: MAP)` |
| 173 U R | `graph_coloring.color_graph` | — | `parameters :: MAP` (`{}`): `strategy` (`"largest_first"`, the NetworkX strategy names); any MAGE metaheuristic key fails with 22N11; `edge_property :: STRING` (`"weight"`, no effect) | `(node :: NODE, color :: INTEGER)` | — |
| 174 U | `gds.dsaturColoring.stream`, `.write` | — | — | `(nodeId :: INTEGER, color :: INTEGER)` | `(nodePropertiesWritten :: INTEGER, colorCount :: INTEGER, configuration :: MAP)` |
| 176 | `gds.k1coloring.stream`, `.write` | — | `maxIterations` (10, no effect), `minCommunitySize`, `batchSize` (10000, no effect) | `(nodeId :: INTEGER, color :: INTEGER)` | `(preProcessingMillis :: INTEGER, computeMillis :: INTEGER, writeMillis :: INTEGER, nodeCount :: INTEGER, colorCount :: INTEGER, ranIterations :: INTEGER, didConverge :: BOOLEAN, configuration :: MAP)` |
| 177 | `gds.greedyFeedbackArcSet.stream`, `.write` | — | — | `(sourceNode :: INTEGER, targetNode :: INTEGER, relationshipId :: INTEGER)` | `writeProperty` set to true on each arc; EdgePropWrite |
| 178 | `set_cover.greedy` | `element_vertexes :: LIST<NODE>`, `set_vertexes :: LIST<NODE>` | — | `(containing_set :: NODE)` | — |
| 180 U | `cycles.get` | — | — | `(cycle_id :: INTEGER, node :: NODE)` | — |
| 181 | `gds.elementaryCircuits.stream` | — | — | `(cycleId :: INTEGER, nodeIds :: LIST<INTEGER>, path :: PATH)` | — |
| 187 | `tsp.solve` | `points :: LIST<NODE>` | `method :: STRING` (`"1.5_approx"`; also `"2_approx"`, `"greedy"`); coordinates from node properties `lat`, `lng` | `(sources :: LIST<NODE>, destinations :: LIST<NODE>)` | — |
| 188 | `vrp.route` | `depot_node :: NODE` | `number_of_vehicles :: INTEGER` (null) | `(from_vertex :: NODE, to_vertex :: NODE)` | — |
| 189 | `gds.isIsomorphic.stream` | `otherNodeLabels`, `otherRelationshipTypes` (select the second projection) | — | `(isomorphic :: BOOLEAN)`; parallel edges are matched by their count, since petgraph's VF2 expects no parallel edges (`isomorphism.rs:793`) | — |
| 190 | `gds.isIsomorphicSubgraph.stream` | as 189 | — | `(isomorphic :: BOOLEAN)`: the second projection is isomorphic to a node-induced subgraph of the first (`isomorphism.rs:870-894`); parallel edges as 189 | — |
| 194 U | `gds.isBipartiteUndirected.stream`, `.write` | — | — | `(nodeId :: INTEGER, side :: INTEGER)`, side 0 or 1; no row when the projection is not bipartite | `(bipartite :: BOOLEAN, nodePropertiesWritten :: INTEGER, configuration :: MAP)` |
| 203 | `gds.isTournament.stream` | — | — | `(tournament :: BOOLEAN, transitive :: BOOLEAN)` | — |
| 204 | `gds.isDegreeSequenceGraphlike.stream` | `degreeSequence :: LIST<INTEGER>` | — | `(graphlike :: BOOLEAN)` | — |
| 205 | `gds.transitiveClosure.stream`, `.write` | — | — | `(sourceNode :: INTEGER, targetNode :: INTEGER)`; a cyclic projection fails with 22N11 | RelWrite |
| 206 | `gds.transitiveReduction.stream`, `.write` | — | — | `(sourceNode :: INTEGER, targetNode :: INTEGER, relationshipId :: INTEGER)`; a cyclic projection fails with 22N11 | `writeProperty` set to true on each kept edge; EdgePropWrite |

## Entry notes

Behaviours the signature does not show, with their evidence. The review that found them is rmp #71 ([lab report](../evidence/lab-sprint-5/report.md#71-mechanical-review)).

| ALG | Behaviour |
|---|---|
| 004, 031 | Under `UNDIRECTED`, `pathExpand` and `algo.all_simple_paths` run MAGE's search unchanged: it follows a node's incoming, then its outgoing relationships (`path.cpp` `PathExpand::DFS`:359, `algo.cpp` `DFS`:75 @ `c72636014a8b`), and both lists hold every incident edge, so a path is returned once per list at each hop (measured: 10 rows for 3 paths from node 0 to node 2, the one-edge path twice, each two-edge path four times). This is lpg's defined semantics (coordinator, rmp #71 DECISION, 2026-10-12). `pathSubgraphAll` lists each relationship once (#71 finding 3). With a `<T>` filter, MAGE's `pathSubgraphNodes` result is undefined: it keeps `std::string_view`s of a local string (`path.cpp:335, 352, 450, 471`); lpg compares type tokens (rmp #69 FINDING 542). |
| 006 | No walk starts at a node without an outgoing edge, as GDS `traversal/RandomWalkTask.java` `run` (#71 finding 1). When every outgoing weight of a node is 0, lpg ends the walk; GDS's `RandomWalkSampler.java` takes the first neighbour, read from source and not run (unverified). |
| 025 | A negative self-loop is a negative cycle and fails with 22N11; petgraph 0.8.3's `floyd_warshall` resets each self-distance to 0 (`floyd_warshall.rs:284-288`), so lpg checks first (#71 finding 2). |
| 032 | An edge of weight `Infinity` makes a path of cost `Infinity`, as in GDS (measured, rmp #483); the shortest-path entries do not cross it, where GDS's Dijkstra gives a row of cost `Infinity`. GDS gives no row for a node whose longest path costs less than 0; lpg gives it (measured, rmp #470). |
| 035 | A weight that is missing, negative or 0 fails with 22N11: Brandes's count of shortest paths needs positive weights (J. Math. Sociol. 25(2), 2001), and with a weight of 0 GDS's figures depend on the order in which its queue settles equal distances (`WeightedForwardTraverser.java`; measured, rmp #483). An edge of weight `Infinity` leads nowhere; GDS walks it. |
| 040 | A node whose outgoing weights add up to 0 sends nothing, as in 042; GDS 2026.09.0 divides by 0 and gives NaN to nodes it reaches (measured, rmp #483). An edge without a weight makes every score NaN, since the norm holds it; GDS leaves the NaN nodes out of the norm. |
| 042 | `semantics: "GRAPHALYTICS"` computes LDBC Graphalytics' PageRank (ldbc_graphalytics_docs @ `c0f8927` `tex/definition.tex:244-266`; reference platform @ `deebd3a` `PageRankJob.java:50-90`, Apache-2.0, ported): ranks start at `1/N`; each of exactly `maxIterations` updates gives `(1 − d)/N + d·(Σ_{u→v} PR(u)/outdeg(u) + S/N)`, `S` the sum of the sinks' ranks. `tolerance` has no effect; `ranIterations` is `maxIterations`, `didConverge` false; `scaler` applies after. Every projected edge counts. `relationshipWeightProperty` or a non-empty `sourceNodes` fails with 22N11. Verified within `1e-10` relative against a power-iteration model on random multigraphs, and within Graphalytics' epsilon `1e-4` on its four PR small graphs (`src/algo/tests_graphalytics.rs`; rmp #145 DECISION 1296). |
| 061, 062 | With `includeIntermediateCommunities`, the write mode writes the list of intermediate communities, as GDS (`LouvainWriteStep.java:68-72`, `LeidenWriteStep.java:71-75`; rmp #71 FINDING 571). |
| 062 | `gamma` at least 0 and `maxLevels` at least 1 are lpg's bounds; GDS's are not known (unverified). |
| 063 | On a tie a node keeps its label when it is among the best, else takes the best label of least hash `mix(label ^ node ^ round)` (coordinator DECISION 575 on rmp #71). Raghavan, Albert and Kumara (Phys. Rev. E 76, 2007) break ties at random; NetworkX keeps a best current label (`label_propagation.py:220-231`). GDS takes the lowest label (`tallyVotes`), which gives one community on the ring of cliques and fails rule Q (rmp #66). A missing or non-numeric relationship or node weight is NaN: a label with a NaN vote never wins, and a node whose labels all weigh NaN keeps its label, as GDS 2026.09.0 does (measured, rmp #149 DECISION 1318). `semantics: "GRAPHALYTICS"` computes LDBC Graphalytics' CDLP (`definition.tex:273-294`; `CommunityDetectionLPJob.java:55-110`, Apache-2.0, ported): synchronous rounds, one vote per projected edge in the run's `orientation` (under `UNDIRECTED` a reciprocal pair votes twice, as Graphalytics counts in- and out-neighbours), the smallest of the most frequent labels, a node without neighbours keeping its label, as the specification defines (ldbc_graphalytics_docs @ `c0f8927`, `tex/definition.tex:283`: "In case a vertex has no neighbors, it retains its current label"), although the reference platform gives it 0 (graphalytics-platforms-reference @ `deebd3a`, `CommunityDetectionLPJob.java:84-97`: `bestLabel` starts at 0 and an empty histogram keeps it); the specification is the normative source, and no Graphalytics validation graph has an isolated vertex (rmp #155 DECISION; test `cdlp_isolated_vertices_keep_their_label`); labels start as in the default; the output is the label itself; the run stops after a round with no change. `relationshipWeightProperty` or `nodeWeightProperty` fails with 22N11. Graphalytics runs pass `orientation: "UNDIRECTED"` and `seedProperty: "id"`. Verified exactly against a synchronous model on random multigraphs and against the four CDLP small graphs (rmp #146 DECISION 1297). |
| 064 | Takes `randomSeed`, which GDS 2026.09.0's SLLPA refuses; it changes no GDS-defined behaviour (coordinator DECISION 575 on rmp #71). |
| 080 | Stops after `maxIterations`, or after an iteration other than the first in which at most ⌊n × `deltaThreshold`⌋ nodes changed community, as GDS's code (`KmeansIterationStopper.java`), not its documentation ("fewer than"). Keeps the last assignment. The restart of least average distance wins, as GDS's documentation, not its code's array reuse. `k` above the node count puts each node in its own community. 22N11: `nodeProperty` a number, not a list; `seedCentroids` not of `k` centroids or not of the property's dimension; `seedCentroids` with `numberOfRestarts` above 1 (coordinator DECISION 575 and FINDING 572 on rmp #71; `src/algo/clustering.rs`). |
| 081 | `samples` counts the point itself, as Campello, Moulavi and Sander (2013) and scikit-learn's `min_samples`: lpg's labels equal scikit-learn 1.10's on every recorded case. GDS leaves the point out, so its labels can differ at the same `samples` (measured on 10 points, `samples` 2 and 3, rmp #470). |
| 082 | Modularity counts a negative community value and its edges, as GDS `ModularityCalculator.create`; conductance skips it, as GDS (rmp #71 FINDING 573). GDS 2026.09.0 computes the row of community -1 but leaves it out of `.stream` (measured, rmp #470). A node without a community gives no row; its edges count in the total weight. GDS gives such nodes a row of their own, community `-9223372036854775808`. Conductance gives a row for every community with an edge, but none where the value is not defined (a missing weight, or weights that add up to 0) (rmp #483). GDS starts a community's sums again after an edge without a weight, so its value for that community depends on the order of the edges (`conductance/Conductance.java`, `setIfAbsent`; measured, rmp #470). |
| 083 | A `threshold` above 0 keeps the edges heavier than it, so an edge without a weight joins no node; it fails with 22N11 without `relationshipWeightProperty`, as in GDS. With a `threshold` of 0, the default, every edge joins its nodes, whatever it weighs, as in GDS. A negative `threshold` fails with 22N11; GDS takes it as 0 (measured, rmp #473). |
| 090, 091 | A parallel edge is never a bridge: removing it leaves its twin. petgraph's `bridges` reports parallel edges, so lpg runs its own low-link search (rmp #67 DECISION 556; checked against edge removal, #71 pass C). |
| 105 | A pair for which a missing weight counts has no similarity and no row, as in GDS (measured, rmp #483). Of parallel edges the one of lowest element identifier gives the weight; GDS takes the first in its loading order, which can be another one. A node filter that names an unknown label or an absent node fails with 22N11, as in GDS (rmp #480). |
| 106 | With `perturbationRate`, a candidate replaces only a neighbour of equal similarity in a full list, as GDS `NeighborList.add`:107-115 (rmp #71 FINDING 573). `randomJoins` candidates are drawn with replacement. Above t·(ln(n·t) + 40), for n nodes and t targets, each node proposes every target once instead: so many draws miss some target of some node with a probability below e^-40, so the neighbours are the exact ones either way, and memory and time no longer grow with the setting (rmp #418). `topK` counts as at most the larger of 10 and n. |
| 112, 113, 115 | The open-source GDS `noCommonNeighbors` counts `node2` as a common neighbour through its self-loop; lpg does not, as NetworkX, whose `common_neighbors` leaves both nodes out. Measured on GDS 2026.09.0 (rmp #470). |
| 112, 113, 115 to 117 | A node outside the graph and an unknown `direction`, relationship type or property fail with 22N11 or 22G03. GDS gives 0 for them, and takes an unknown `direction` as `OUTGOING` (measured, rmp #480). |
| 120 | `gds.triangles` leaves out the triangles of a node whose degree exceeds `maxDegree`, as the counts of `gds.triangleCount` do and as GDS documents the key (`triangle-count/specific-configuration.adoc`). GDS's own listing accepts the key and ignores it (`TriangleStream.java`; measured on 2026.09.0, rmp #470). |
| 121 | `semantics: "GRAPHALYTICS"` computes LDBC Graphalytics' coefficient (`definition.tex:296-321`; `LocalClusteringCoefficientJob.java:43-69`, Apache-2.0, ported) and does not force `UNDIRECTED`: `N(v)` is the set of `v`'s in- and out-neighbours other than `v`, `t` the ordered pairs of `N(v)` joined by an edge in the run's orientation, the coefficient `t / (d (d − 1))`, `d = |N(v)|`, 0 when `d < 2`. Parallel edges count once and self-loops never (Graphalytics' graphs have neither, `definition.tex:28`). Under `UNDIRECTED` it equals the default coefficient on every node without a self-loop. `triangleCountProperty` fails with 22N11. Verified exactly against a model on random multigraphs and within epsilon `1e-4` on the four LCC small graphs (rmp #147 DECISION 1298). |
| 149 | Once a removal leaves the root one child, the root is a leaf candidate with its child's edge weight, and the result is a tree of `k` nodes. GDS re-queues such a root for growth (`KSpanningTree.java:213-218`): on graph `kq`, k 4, GDS 2026.09.0 writes 2 nodes and reports `effectiveNodeCount` 4; lpg writes 4 (measured, [`gds-probes-71c.txt`](../evidence/lab-sprint-5/raw/gds-probes-71c.txt); #71 finding C4). |
| 151 | Exact count: determinants modulo two primes near 2^61, joined by the Chinese remainder theorem. When the diagonal bound reaches the modulus (about 2^123), nalgebra's `f64` determinant, copied (rmp #417), decides the range; its relative error measured 2.1e-14 and 2.5e-15 (#71 finding C5). A general error bound for nalgebra's LU determinant is not proved (unverified). |
| 153 | A tie between two distances never replaces the parent of an earlier round, so edges of weight 0 close no cycle (rmp #485). |
| 154 | The best node is detached from its parent before the other roots are pruned, so the result is the subtree of best value. GDS's `pruneUnnecessarySubTrees` prunes it with the root above it: on graph `pp`, GDS 2026.09.0 returns no node, lpg node 1, prize 10 (measured, [`gds-probes-71c.txt`](../evidence/lab-sprint-5/raw/gds-probes-71c.txt); #71 finding C4). |
| 155, 157 | A capacity that is missing, negative or infinite, a cost that is missing or infinite, an empty or repeated list of ends, and a node that is both source and target fail with 22N11; capacities whose sum is no FLOAT fail with 22003. A negative cost counts, as in NetworkX. GDS refuses negative capacities and costs and wrong ends; it gives no flow for a missing capacity and never ends on a missing cost (measured, rmp #481). |
| 176 | The number of colours depends on the order in which the nodes are visited, so lpg may use one colour more than GDS (user decision, rmp #470): 21 of 256 validated calls do, 3 instead of 2 (10 calls) or 4 instead of 3 (11 calls); no call uses two more ([V-ALGO](../evidence/golden-validation/README.md)). |
| 178 | Classic greedy (Johnson 1974; Chvátal 1979), not MAGE's random order (rmp #68 DECISION 560; Verification, row 178). |

## Verification

Rules (TS-25 Verification). Oracles run outside the crate ([plan](../evidence/planning/sprint-5-plan.md) §3.3): GDS 2026.09.0 in Docker at `concurrency` at most 4; NetworkX 3.7 in the laboratory virtual environment; MAGE in its Docker image; petgraph on a `petgraph::Graph` built from the same edges, for the entries lpg runs through petgraph's own function. Comparisons:

- **X**: exact equality: integers, booleans, node and edge sets, paths where the result is unique.
- **F**: floats, `|a − b| ≤ t · max(1, |b|)`, with `t` the entry's `tolerance` or `epsilon` parameter where it has one, else 1e-9.
- **P**: partitions equal up to renaming of their identifiers.
- **V**: the result satisfies the problem's definition, and its objective value (cost, size, weight, number of colours) equals the oracle's under F; used where the reference result is not unique.
- **Q**: parity entry: bit-equal results at `concurrency` 1 to 16, and the quality measure in the row. "Ring of cliques": 4 cliques of 6 nodes, each joined to the next by one edge, whose planted partition is the cliques.

Limitation. lpg's CSV import numbers nodes in the string order of `id:ID` (0, 1, 10, 11, …), Neo4j in numeric order, so the two adjacencies list neighbours in different orders (rmp #67 FINDING 558). The second GDS oracle runs, in lpg's node order (`.o`), project through a Cypher aggregation that also lists neighbours in a different order from GDS's native projection (#71 findings C2, C6). Where a heuristic's result depends on ties, a GDS result is therefore not GDS's algorithm on lpg's adjacency. Two rule-V cases differ from GDS for this reason: ALG-149 on karate, k 5 (weight 7, GDS 5; GDS's algorithm, ported, gives lpg's tree on lpg's numbering) and ALG-153 unweighted on `uniform60` (9 edges, GDS 10; the first join takes another target at the same hop distance).

| ALG | Oracle | Rule |
|---|---|---|
| 001 | GDS `gds.bfs.stream` | V: same node set, each node at its BFS depth |
| 002 | GDS `gds.dfs.stream` | V: a DFS preorder of the projection over the same node set |
| 003 | MAGE `neighbors.*` | X |
| 004 | MAGE `path.*` | X (paths and node sets); with a `<T>` filter, `pathSubgraphNodes` node sets only (Entry notes) |
| 006 | — | Q: every walk is a walk of the projection, `walkLength` long or ending at a node with no out-edge; `walksPerNode` walks per start node with an outgoing edge, none from the others; over 10 000 walks with `returnFactor` = `inOutFactor` = 1, each node's first-step frequencies within 4 standard errors of its weighted out-edge probabilities |
| 007 | GDS | V: a topological order of the same node set; `maxDistanceFromSource` X |
| 008 | NetworkX `ancestors`, `descendants` | X |
| 009 | NetworkX `has_path` | X |
| 011 | NetworkX `immediate_dominators`, `dominance_frontiers` | X |
| 013 | NetworkX `shortest_path_length`, `shortest_path` | X lengths; V paths |
| 014 | GDS (both procedures) | F costs; V paths |
| 015 | NetworkX `bidirectional_dijkstra` | F cost; V path |
| 018 | GDS | F costs; V paths |
| 019 | GDS | F costs; V paths; `isNegativeCycle` X |
| 020 | NetworkX `negative_edge_cycle`, `find_negative_cycle` | X existence; V: the cycle's weight is negative |
| 021 | NetworkX `single_source_bellman_ford` | F costs; V paths |
| 023 | GDS | F costs; V paths |
| 024 | NetworkX `johnson`; petgraph `johnson` | F |
| 025 | NetworkX `floyd_warshall` | F |
| 026 | NetworkX `all_pairs_shortest_path_length` | X |
| 027 | GDS | F |
| 028 | NetworkX `all_shortest_paths` | X (path sets) |
| 029 | GDS | F costs in order; V paths |
| 030 | petgraph `k_shortest_path` | F |
| 031 | NetworkX `all_simple_paths` with `cutoff` | X (path sets) |
| 032 | GDS | F cost; V path |
| 034 | GDS | F |
| 035 | GDS, without sampling | F |
| 038 | GDS | F |
| 039 | GDS | F |
| 040 | GDS | F |
| 041 | MAGE `katz_centrality.get` | F (`epsilon`) |
| 042 | GDS | F |
| 043 | GDS `gds.pageRank` with `sourceNodes` | F |
| 044 | GDS | F |
| 045 | GDS | F |
| 059 | GDS at `concurrency` 1 | Q: with `propagationProbability` 1, the spread equals the exact greedy reachability cover; at the default, the spread of lpg's seed set is at least GDS's minus 3 standard errors, both re-estimated with 10 000 cascades |
| 061 | GDS | Q: the ring of cliques gives its planted partition (P); karate-club modularity recorded with GDS's |
| 062 | GDS | Q: as 061 |
| 063 | GDS | Q: as 061 |
| 064 | GDS | Q: on the ring of cliques each node's strongest label is its clique; karate-club result recorded with GDS's |
| 065 | GDS | Q: as 061 |
| 076 | — | Q: the ring of cliques with `num_clusters` 4 gives its planted partition (P); modularity recorded |
| 077 | — | Q: as 076; ratio-cut value recorded |
| 078 | GDS at `concurrency` 1 with `randomSeed` | Q: cut weight at least GDS's on the same graph; the optimum, enumerated on graphs of at most 12 nodes, recorded |
| 080 | GDS at `concurrency` 1 with `randomSeed` | Q: four well-separated planted clusters give their partition (P); inertia at most GDS's under F |
| 081 | GDS | Q: planted clusters with noise points give their partition (P), noise labels equal |
| 082 | GDS `gds.modularity`, `gds.conductance`; NetworkX `modularity`, `partition_quality`, `constant_potts_model` | F |
| 083 | GDS | P; with `seedProperty`, unseeded components are numbered in root order and GDS's in `setIdOf` call order (`HugeAtomicDisjointSetStruct.java:131-147`), so their ids may differ (#71 pass C) |
| 084 | NetworkX `connected_components` | P |
| 085 | GDS | P |
| 086 | NetworkX `condensation` | P members; X component edges |
| 089 | NetworkX `biconnected_component_edges` | P on edges |
| 090 | GDS | X |
| 091 | GDS | X (unordered pairs, `remainingSizes`) |
| 093 | GDS | X |
| 105 | GDS (both procedures) | F; V where `topK` cuts through equal similarities |
| 106 | exact brute-force top-K; GDS at `concurrency` 1 with `randomSeed` | Q: recall against the exact top-K at least GDS's on the same graph |
| 107 | GDS functions | F |
| 112 | GDS function | F |
| 113 | GDS function | F |
| 114 | GDS function | F |
| 115 | GDS function | F |
| 116 | GDS function | F |
| 117 | GDS function | F |
| 120 | GDS `gds.triangleCount`, `gds.triangles` | X |
| 121 | GDS | F |
| 123 | NetworkX `eccentricity`, `diameter`, `radius` | X unweighted; F weighted |
| 128 | NetworkX `girth` | X |
| 143 | NetworkX `laplacian_matrix` | F |
| 147 | GDS | V: total weight F |
| 149 | GDS | V: a tree of `k` nodes; total weight F |
| 151 | determinant of the reduced Laplacian over rationals (Python `fractions`) | X |
| 153 | GDS | V: a tree reaching every reachable target; total weight F |
| 154 | GDS | V: a tree; `totalWeight` and `sumOfPrizes` F |
| 155 | GDS | V: capacities and conservation hold; `totalFlow` F |
| 157 | GDS | V: as 155; `totalFlow`, `totalCost` F |
| 161 | NetworkX `max_weight_matching` (`maxcardinality`), `is_maximal_matching` | V: matching size equal; greedy form a maximal matching |
| 163 | NetworkX `hopcroft_karp_matching` | X size |
| 169 | NetworkX `find_cliques` | X (clique sets) |
| 171 | GDS | X |
| 173 | NetworkX `greedy_color`, same strategy and node order | V: proper colouring; number of colours equal |
| 174 | petgraph `dsatur_coloring` | V: proper colouring; number of colours equal |
| 176 | GDS at `concurrency` 1 | Q: proper colouring with at most one colour more than GDS |
| 177 | petgraph `greedy_feedback_arc_set` | X; V: removing the arcs leaves a DAG |
| 178 | classic greedy (Johnson 1974; Chvátal 1979) | V: a cover; size equal to the classic greedy's; equal to the exhaustive optimum on the fixtures where it is known. MAGE's `set_cover.greedy` picks sets in random order (6, 4, 7 sets in three runs; [lab report](../evidence/lab-sprint-5/report.md) §#67 and #68 and §#71, row 178) and is not an oracle (coordinator, rmp #71 DECISION, 2026-10-12) |
| 180 | MAGE `cycles.get` | X (cycles as node sets) |
| 181 | NetworkX `simple_cycles` | X (cycles up to rotation) |
| 187 | optimum enumerated on graphs of at most 9 nodes | V: a tour of every point; cost at most 2 times (`2_approx`) or 1.5 times (`1.5_approx`) the optimum |
| 188 | optimum enumerated on graphs of at most 9 nodes | Q: every non-depot node on exactly one route, each route starts and ends at the depot, at most `number_of_vehicles` routes; no 2-opt move shortens a route; ratio to the optimum recorded |
| 189 | NetworkX `is_isomorphic` on multigraphs | X |
| 190 | petgraph `is_isomorphic_subgraph` | X |
| 194 | NetworkX `is_bipartite`, bipartite `sets` | X; V sides |
| 203 | NetworkX `is_tournament`, `is_directed_acyclic_graph` (a tournament is transitive exactly when acyclic) | X |
| 204 | NetworkX `is_graphical` | X |
| 205 | NetworkX `transitive_closure_dag` | X |
| 206 | NetworkX `transitive_reduction` | X |
