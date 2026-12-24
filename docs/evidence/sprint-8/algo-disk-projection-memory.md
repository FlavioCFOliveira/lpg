# Algorithm disk projection and memory closure: measurements (rmp #93, #94, #95)

Measurements taken on 2026-12-10 for the disk projection (rmp #93), the 97 entries over it (rmp #94) and the charging of algorithm memory (rmp #95). Design: [M-S8Q](04-query-algo-design.md) Q5 and Q6. Rules: [TS-25](../../technical-spec/algorithms.md#ts-25-graph-algorithms) Projection and Memory.

**Environment.** Linux 7.0.0-48-generic, x86-64, 30 GiB RAM; Rust stable toolchain of the repository; debug test profile (`cargo nextest`). Graph data and spill files in `/tmp/lpgram` (a RAM-backed `tmpfs`), build output in `/dev/shm`. These are correctness measurements of heap and reservations, which do not depend on the storage medium; they say nothing about I/O performance or durability on persistent storage. No timing was measured.

## 1. Method

- **Heap.** The test binary's global allocator is `allocation-counter` 0.8.1 (dev-dependency), which counts the heap of the current thread. A run's heap growth is the peak of the calling thread during the entry, plus the sum of the peaks of every worker thread (`algo::sched::workers` measures each). The bookkeeping that `spawn_scoped` allocates on the calling thread is freed by the worker, so the spawn is excluded (`allocation_counter::opt_out`); otherwise the caller's count never returns it. The counter's `realloc` is the default allocate, copy and free, so a vector that grows holds its old and its new buffer at once; the run charges both (`Mem::push`, `RowSpool`, `Mem::sort_budget`).
- **Reservation.** The accountant's peak during the entry minus its use at the start (`MemoryAccountant::reset_peak`, test only).
- **Check.** `algo::mem_check` asserts, on every run under test, heap growth ≤ reservation + 256 KiB (`mem_check::TOLERANCE`: block buffers of array readers, 4 KiB each, scan chunks, spool record buffers, scheduler slots). Runs with a trace sink are not checked (trace texts are test-only), nor the runs of the fault-storage test, whose storage logs every call on the reading thread.

## 2. Projection build (rmp #93)

`algo::tests::projection_heap_does_not_grow_with_the_edges`: the laboratory generator's uniform graph, n = 300, every sort spilling past an operator quota of 64 KiB, heap peak of the second (warm) build, whose pages are cached, so that the buffer pool's own growth is left out.

| Edges m | Heap peak of the build |
|---|---|
| 24 000 | 515 327 B |
| 96 000 | 478 005 B |

The build's heap does not grow with m. At m = 6 000 and 24 000 the warm heap was 442 671 B and 515 327 B: below about 24 000 edges, the scan chunks (4 096 entries) and the sort workspaces are not yet full.

## 3. Worker reduction (rmp #95)

`algo::tests::worker_reduction_keeps_the_results`: n = 6 000, m = 6 000, ALG-035 betweenness with `samplingSize` 8, asked for 8 workers under transaction memory limits lowered by 1/16 per step from 6 MiB. Betweenness keeps 49 bytes per node per worker. The lowest limit that succeeded ran **1 worker under 747 825 B**, and every run that succeeded with fewer than 8 workers returned the rows of the unrestricted run at `concurrency` 4, bit for bit.

## 4. `c_alg` per entry (rmp #95)

`algo::tests_exit::lab_c_alg` (ignored, laboratory): each stream call of the exit table on two seeded random graphs of the exit graph's schema, n = 250 and n = 1 000, m = n (sparse, so that exponential outputs stay small). `c_alg = (heap(1000) − heap(250)) / 750`, which cancels the fixed buffers; the reservation per node at n = 1 000 is given beside it. Both include the output spool's memory, which grows with the rows. Every measured run passed the memory check (heap growth ≤ reservation + 256 KiB) at both sizes. The reservation per node is the run's total reservation divided by n, rounded up by the 128 KiB reservation chunks, and `c_alg` is a slope, so a `c_alg` above the reservation per node (035, 081, 106, 143) does not mean an uncharged allocation; the check is the criterion.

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

Not measured (no row):

- 031, 169, 171, 180, 181, 189, 190: left out, their time grows exponentially on a random graph (`EXPONENTIAL` in the test).
- 025 Floyd-Warshall, 026 Seidel, 188 vehicle routing: at n = 1 000 the class-C pre-check refused the run with 51N72 before computing (55 922 176, 57 019 136 and 31 986 176 bytes requested against the test database's cap); at n = 250 they ran within their reservation.
- 205, 206: the random graphs hold cycles; the entries require a directed acyclic graph (22N11).
- 107, 112 to 117 (functions, no projection and no node state), and 149 (write mode only): the lab measures stream procedures.

## 5. Findings

- **Uncharged state found and charged:** ALG-105's adjacency copy (`row`, `col`, `wts`, O(E), now a derived CSR on disk), ALG-006's collected walks (now spooled per block), the Louvain and Leiden levels (memberships, identifiers, colouring, maps), the class-C working sets of ALG-180 (cycle buffers) and ALG-188 (savings list and sort scratch: the bound is now 32·N² + 64·N bytes, not 16·N²), and the copy of every growing vector.
- **Headroom.** Without it, a projection sort or the output spool took the last of the transaction's memory limit and the next step (the next sort, the spool's write buffer, the `CALL` operator's batch) failed with 51N73. Each now leaves 512 KiB free (`algo::mem::HEADROOM`), as the worker reduction does.
- **Fixed overhead of a run.** Reservations are made in chunks of 128 KiB (`query::exec::CHUNK`) per reservation holder; a run holds about 0.5 to 0.7 MiB before any node state (the build's sort workspaces, the run's own chunk, the output spool).

## 6. Limits of these measurements

- The algorithm suites run on graphs of at most a few thousand nodes, so a missing O(N) charge smaller than 256 KiB per run is not detected there; the larger graphs of `a_sample_of_each_class_runs_under_a_limit_below_the_projection` (n = 4 000, m = 80 000) and `lab_c_alg` (n = 1 000) cover a sample of entries only.
- The block spools of `Sched::map_spooled` (ALG-006, 024, 027) are charged to the memory cap but not to the transaction's memory limit: worker threads hold no transaction.
- `c_alg` is a heap difference on two graph sizes of one density; entries whose state depends on the degree distribution or on the output size (clique and cycle enumeration, all-pairs outputs) have other constants on other graphs.
