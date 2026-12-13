# algorithms/components.alg - connectivity entries ALG-083 to ALG-093 (rmp #128; TS-30 Suites).
#
# Purpose: what each connectivity entry costs on wiki-Talk (directed) and kgs (undirected).
# Data: synthetic size rounds, graphalytics:wiki-Talk, graphalytics:kgs.
#
# Pattern: Lucene conf/*.alg rounds of a setting (lucene/benchmark @ 3d903e3) and
# luceneutil per-task competitions (@ 0617f58), both Apache-2.0; the study table
# with each entry's input, parameters, complexity and memory class is rmp #128's
# DECISION comments.
#
# Rounds: parallel entries run in a "ConcRounds" sequence over concurrency 1, 2, 4,
# 8, 16 (column conc); single-thread entries pass concurrency=1. "SizeRounds"
# reload a seeded synthetic graph (LPG_BENCH_SEED, Zipf skew synthetic.skew) at
# each size (columns n, m), so the panel fits the growth exponent; entries there
# pass their concurrency explicitly. "CapRounds" reopen the last dataset under the
# memory.cap values (column cap).
# Synthetic properties (vectors, coordinates, prizes, capacities) are written by
# a "prep-*" step: a gql: value of a no-op ALG-204 call on an empty projection
# (label Prep) runs the SET once; values are a fixed-constant hash of the node
# key, the same in every process (lpg-bench has no GQL statement task: rmp #128).
#
# Metrics to read: elapsedSec per named sequence and round; the phase split
# (algorithm.projection.* against algorithm.compute.*; phase.* of the *-phases
# sequences, 3 computations on one projection); speedup, efficiency and the
# Karp-Flatt serial fraction over ConcRounds; the growth exponent over
# SizeRounds next to the complexity of the #128 table; heap peak and
# store.spill_bytes; the cache verdict and the CacheSweep tables of CapRounds;
# refusals (51N72, 51N73) and failures, which are findings.
#
# Checks: every Algorithm and AlgorithmPhases run records its result checksum
# keyed by routine, configuration without concurrency, and data version, so
# each repetition and every concurrency must agree (TS-25 Determinism,
# FR-ALG-006); GraphalyticsKernel compares with the reference outputs; QueryAll
# keys each function call by query and parameters.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/algorithms/components.alg
#      (I/O and durability columns are valid on persistent storage only.)

graph.source=synthetic
memory.cap=1G
batch.size=1000
concurrency=conc:1:2:4:8:16
synthetic.types=2
report.metrics=algorithm.projection.duration,algorithm.projection.peak_bytes,algorithm.compute.duration,algorithm.compute.peak_bytes,page_cache.hits,page_cache.page_faults,page_cache.evictions,page_cache.evicted_unused,store.spill_bytes
log.step=0
task.max.depth.log=1
synthetic.skew=1.0

# --- Size rounds: round-based entries ALG-083 (O(D·m)) and ALG-093 (O(R·(n+m))).
SetProp(graph.source, synthetic)
SetProp(synthetic.nodes, n:25000:50000:100000:200000)
SetProp(synthetic.edges, m:100000:200000:400000:800000)
{ "SizeRounds"
    ResetSystemErase
    CreateDatabase
    BulkImport
    CreateIndex(range, node, N, id)
    OpenSession
    { "083-wcc-sweep" Algorithm(083, concurrency=4, nodeLabels=N) } : 2
    { "093-kcore-sweep" Algorithm(093, concurrency=4, nodeLabels=N) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 4

# --- wiki-Talk (directed): WCC with the Graphalytics reference, SCC, condensation.
SetProp(graph.source, graphalytics:wiki-Talk)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "ConcRounds-wt"
    { "083-wcc" Algorithm(083, nodeLabels=V, relationshipTypes=E) } : 2
    { "083-graphalytics-wcc" GraphalyticsKernel(wcc) } : 2
    NewRound
} : 5
{ "085-scc" Algorithm(085, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 3
{ "086-condensation" Algorithm(086, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 3
{ "083-wcc-phases" AlgorithmPhases(083, computes=3, concurrency=4, nodeLabels=V, relationshipTypes=E) }
{ "085-scc-phases" AlgorithmPhases(085, computes=3, concurrency=1, nodeLabels=V, relationshipTypes=E) }
{ "086-condensation-phases" AlgorithmPhases(086, computes=3, concurrency=1, nodeLabels=V, relationshipTypes=E) }
CloseSession
CloseDatabase

# --- kgs (undirected): undirected-only entries (U) and the k-core.
SetProp(graph.source, graphalytics:kgs)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "ConcRounds-kgs"
    { "093-kcore" Algorithm(093, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 2
    { "083-wcc-kgs" Algorithm(083, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 2
    { "083-graphalytics-wcc-kgs" GraphalyticsKernel(wcc) } : 2
    NewRound
} : 5
{ "084-connected-components" Algorithm(084, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 3
{ "089-biconnected" Algorithm(089, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 3
{ "090-articulation-points" Algorithm(090, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 3
{ "091-bridges" Algorithm(091, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 3
{ "093-kcore-phases" AlgorithmPhases(093, computes=3, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) }
{ "084-connected-components-phases" AlgorithmPhases(084, computes=2, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) }
{ "089-biconnected-phases" AlgorithmPhases(089, computes=2, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) }
{ "090-articulation-points-phases" AlgorithmPhases(090, computes=2, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) }
{ "091-bridges-phases" AlgorithmPhases(091, computes=2, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) }

# --- Memory caps on kgs: ALG-089 (class C, ~16 B per edge) and the B* low-link entries.
CloseSession
CloseDatabase
SetProp(memory.cap, cap:64M:256M:1G)
{ "CapRounds"
    OpenDatabase
    OpenSession
    { "cap-084-connected-components" Algorithm(084, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 2
    { "cap-089-biconnected" Algorithm(089, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 2
    { "cap-090-articulation-points" Algorithm(090, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 2
    { "cap-091-bridges" Algorithm(091, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 2
    { "cap-093-kcore" Algorithm(093, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 3
CacheSweep(cap-089-biconnected)
CacheSweep(cap-090-articulation-points)

RepSumByNameRound
RepSumByName
