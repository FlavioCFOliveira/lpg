# algorithms/matching.alg - matching entries ALG-161 and ALG-163 (rmp #128; TS-30 Suites).
#
# Purpose: what the matching entries cost on KNOWS, the Portal BASE bipartite graph and kgs.
# Data: synthetic size rounds, snb:quick (KNOWS), portal-base:quick, graphalytics:kgs.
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
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/algorithms/matching.alg
#      (I/O and durability columns are valid on persistent storage only.)

graph.source=synthetic
memory.cap=2G
batch.size=1000
concurrency=conc:1:2:4:8:16
synthetic.types=2
report.metrics=algorithm.projection.duration,algorithm.projection.peak_bytes,algorithm.compute.duration,algorithm.compute.peak_bytes,page_cache.hits,page_cache.page_faults,page_cache.evictions,page_cache.evicted_unused,store.spill_bytes
log.step=0
task.max.depth.log=1
synthetic.skew=1.0

# --- Size rounds: maximum matching (O(n^3), petgraph matching.rs:337).
SetProp(graph.source, synthetic)
SetProp(synthetic.nodes, n:250:500:1000:2000)
SetProp(synthetic.edges, m:1000:2000:4000:8000)
{ "SizeRounds"
    ResetSystemErase
    CreateDatabase
    BulkImport
    CreateIndex(range, node, N, id)
    OpenSession
    { "161-maximum-matching-sweep" Algorithm(161, concurrency=1, nodeLabels=N) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 4

# --- LDBC SNB SF0.1 KNOWS: maximum and greedy matching.
SetProp(graph.source, snb:quick)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, Person, id)
CreateIndex(range, node, Place, id)
CreateIndex(range, node, TagClass, id)
CreateIndex(range, node, Tag, id)
OpenSession
{ "161-maximum-matching" Algorithm(161, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS) } : 3
{ "161-greedy-matching" Algorithm(161, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS, greedy=true) } : 3
{ "161-maximum-matching-phases" AlgorithmPhases(161, computes=3, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS) }
CloseSession
CloseDatabase

# --- Portal BASE quick: maximum bipartite matching of the Entity-Contract graph.
SetProp(graph.source, portal-base:quick)
ResetSystemErase
CreateDatabase
BulkImport
OpenSession
{ "163-bipartite-matching" Algorithm(163, concurrency=1, nodeLabels=gql:RETURN ['Entity', 'Contract'], relationshipTypes=gql:RETURN ['CONTRACTS', 'AWARDED_TO', 'INVITED_TO']) } : 3
{ "163-bipartite-matching-phases" AlgorithmPhases(163, computes=3, concurrency=1, nodeLabels=gql:RETURN ['Entity', 'Contract'], relationshipTypes=gql:RETURN ['CONTRACTS', 'AWARDED_TO', 'INVITED_TO']) }
CloseSession
CloseDatabase

# --- kgs (U): greedy maximal matching (petgraph UnGraph copy, n*64 + m*48 B reserved).
SetProp(graph.source, graphalytics:kgs)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "161-greedy-matching-kgs" Algorithm(161, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, greedy=true) } : 3
{ "161-greedy-matching-kgs-phases" AlgorithmPhases(161, computes=2, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, greedy=true) }

# --- Memory caps on kgs: the class-C copy.
CloseSession
CloseDatabase
SetProp(memory.cap, cap:512M:1G:2G)
{ "CapRounds"
    OpenDatabase
    OpenSession
    { "cap-161-greedy-matching-kgs" Algorithm(161, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, greedy=true) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 3
CacheSweep(cap-161-greedy-matching-kgs)

RepSumByNameRound
RepSumByName
