# calibration/algorithms.alg - A/A precision and sensitivity of the
# algorithm suite (rmp #129; TS-30 Benchmark framework, Calibration).
#
# Purpose: the representative subset of algs/algorithms/ that the
# calibration compares with itself over 20 process iterations and with a
# planted cost. The 16 family files take from minutes to hours per process,
# so the suite cannot run 20 iterations within the calibration's 8-hour
# budget; this file keeps one entry of each main family on prefixes of
# wiki-Talk (the directed graph of traversal.alg, centrality.alg and
# components.alg), at each entry's default concurrency: degree (034,
# centrality), PageRank (042, centrality), sampled betweenness (035,
# centrality), label propagation (063, community), WCC (083,
# components), k-core (093, components) and triangle count (120,
# structure), each through Algorithm (projection and
# computation; results checked by the algorithm tasks' row checksums).
#
# Rounds 1-2 ("Size"): wiki-Talk prefixes of 500 vertices (15 147 edges)
# and 2 000 vertices (132 461 edges), nested, so that the A/A coefficient of variation can be read at two
# input sizes (minimal stable input).
# Repetitions: 8 runs of each entry (warm.skip 3 + 5): a pilot process with
# 13 runs at 5 000 and 20 000 vertices took 172 s (Louvain alone 59 s, so
# it is left out), and one with 8 runs at 2 000 and 8 000 vertices 43 s,
# which 160 processes cannot afford; this file takes about 14 s.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench compare --baseline . algs/calibration/algorithms.alg

graph.source=graphalytics:wiki-Talk:prefix(n=asize)
asize=n:500:2000
batch.size=1000
memory.cap=1G
log.step=0
task.max.depth.log=1

{ "Size"
    ResetSystemErase
    CreateDatabase
    BulkImport
    CreateIndex(range, node, V, id)
    OpenSession
    { "034-degree" Algorithm(034, nodeLabels=V, relationshipTypes=E) } : 8
    { "042-pagerank" Algorithm(042, nodeLabels=V, relationshipTypes=E) } : 8
    { "035-betweenness-sampled" Algorithm(035, nodeLabels=V, relationshipTypes=E, samplingSize=64, samplingSeed=0) } : 8
    { "063-label-propagation" Algorithm(063, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 8
    { "083-wcc" Algorithm(083, nodeLabels=V, relationshipTypes=E) } : 8
    { "093-kcore" Algorithm(093, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 8
    { "120-triangle-count" Algorithm(120, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 8
    CloseSession
    CloseDatabase
    NewRound
} : 2

RepSumByNameRound
