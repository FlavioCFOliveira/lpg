# algorithms/flow.alg - flow entries ALG-155 and ALG-157 (rmp #128; TS-30 Suites).
#
# Purpose: what the flow entries cost on KNOWS, kgs (157) and over size rounds; ALG-155 on kgs
# is the opt-in file flow-kgs.alg.
# Data: synthetic size rounds with synthetic capacities, snb:quick (KNOWS), graphalytics:kgs (157).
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
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/algorithms/flow.alg
#      (I/O and durability columns are valid on persistent storage only.)

graph.source=synthetic
memory.cap=4G
batch.size=1000
concurrency=conc:1:2:4:8:16
synthetic.types=2
report.metrics=algorithm.projection.duration,algorithm.projection.peak_bytes,algorithm.compute.duration,algorithm.compute.peak_bytes,page_cache.hits,page_cache.page_faults,page_cache.evictions,page_cache.evicted_unused,store.spill_bytes
log.step=0
task.max.depth.log=1
synthetic.skew=1.0

# --- Size rounds with synthetic capacities and costs: ALG-155 (O(n^2 m) generic push-relabel) and ALG-157.
SetProp(graph.source, synthetic)
SetProp(synthetic.nodes, n:2000:4000:8000:16000)
SetProp(synthetic.edges, m:8000:16000:32000:64000)
{ "SizeRounds"
    ResetSystemErase
    CreateDatabase
    BulkImport
    CreateIndex(range, node, N, id)
    OpenSession
    # prep: synthetic edge capacity e.cap in 1..100 and cost e.cost in 1..50 between :N nodes (fixed-constant hash of the end ids)
    { "prep-capacity-N" -Algorithm(204, concurrency=1, nodeLabels=Prep, degreeSequence=gql:MATCH (a:N)-[e]->(b:N) SET e.cap = MOD(a.id * 7919 + b.id * 104729 + 1, 100) + 1.0 SET e.cost = MOD(a.id * 104729 + b.id * 7919 + 3, 50) + 1.0 RETURN [1, 1] AS d) }
    { "155-max-flow-sweep" Algorithm(155, concurrency=4, nodeLabels=N, sourceNodes=gql:MATCH (n:N {id: 0}) RETURN n, targetNodes=gql:MATCH (n:N {id: 1}) RETURN n, capacityProperty=cap) } : 2
    { "157-min-cost-flow-sweep" Algorithm(157, concurrency=1, nodeLabels=N, sourceNodes=gql:MATCH (n:N {id: 0}) RETURN n, targetNodes=gql:MATCH (n:N {id: 1}) RETURN n, capacityProperty=cap, costProperty=cost) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 4

# --- LDBC SNB SF0.1 KNOWS: maximum flow between two persons, capacity creationDate.
SetProp(graph.source, snb:quick)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, Person, id)
CreateIndex(range, node, Place, id)
CreateIndex(range, node, TagClass, id)
CreateIndex(range, node, Tag, id)
OpenSession
{ "ConcRounds-snb"
    { "155-max-flow" Algorithm(155, nodeLabels=Person, relationshipTypes=KNOWS, sourceNodes=gql:MATCH (p:Person) RETURN p ORDER BY p.id LIMIT 1, targetNodes=gql:MATCH (p:Person) RETURN p ORDER BY p.id DESC LIMIT 1, capacityProperty=creationDate) } : 3
    NewRound
} : 5
{ "155-max-flow-phases" AlgorithmPhases(155, computes=3, concurrency=4, nodeLabels=Person, relationshipTypes=KNOWS, sourceNodes=gql:MATCH (p:Person) RETURN p ORDER BY p.id LIMIT 1, targetNodes=gql:MATCH (p:Person) RETURN p ORDER BY p.id DESC LIMIT 1, capacityProperty=creationDate) }
CloseSession
CloseDatabase

# --- kgs (UNDIRECTED, weight as capacity and as cost): minimum-cost flow 239044 -> 832246 (832246 has one edge).
SetProp(graph.source, graphalytics:kgs)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "157-min-cost-flow" Algorithm(157, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, sourceNodes=gql:MATCH (n:V {id: 239044}) RETURN n, targetNodes=gql:MATCH (n:V {id: 832246}) RETURN n, capacityProperty=weight, costProperty=weight) } : 3
{ "157-min-cost-flow-phases" AlgorithmPhases(157, computes=2, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, sourceNodes=gql:MATCH (n:V {id: 239044}) RETURN n, targetNodes=gql:MATCH (n:V {id: 832246}) RETURN n, capacityProperty=weight, costProperty=weight) }

# --- Memory caps on kgs: ALG-157's residual network O(E) (class C).
CloseSession
CloseDatabase
SetProp(memory.cap, cap:512M:1G:4G)
{ "CapRounds"
    OpenDatabase
    OpenSession
    { "cap-157-min-cost-flow" Algorithm(157, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, sourceNodes=gql:MATCH (n:V {id: 239044}) RETURN n, targetNodes=gql:MATCH (n:V {id: 832246}) RETURN n, capacityProperty=weight, costProperty=weight) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 3
CacheSweep(cap-157-min-cost-flow)

RepSumByNameRound
RepSumByName
