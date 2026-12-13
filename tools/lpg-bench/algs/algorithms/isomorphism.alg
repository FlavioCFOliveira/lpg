# algorithms/isomorphism.alg - isomorphism entries ALG-189 and ALG-190 (rmp #128; TS-30 Suites).
#
# Purpose: what VF2 costs on equal projections over size rounds and on patterns of the SNB
# Place hierarchy.
# Data: synthetic size rounds, snb:quick (Place hierarchy).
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
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/algorithms/isomorphism.alg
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

# --- Size rounds: VF2 with the second projection equal to the first (the matching path, O(n^2) best case).
SetProp(graph.source, synthetic)
SetProp(synthetic.nodes, n:1000:2000:4000:8000)
SetProp(synthetic.edges, m:4000:8000:16000:32000)
{ "SizeRounds"
    ResetSystemErase
    CreateDatabase
    BulkImport
    CreateIndex(range, node, N, id)
    OpenSession
    { "189-isomorphic-sweep" Algorithm(189, concurrency=1, nodeLabels=N, relationshipTypes=T0, otherNodeLabels=N, otherRelationshipTypes=T0) } : 2
    { "190-subgraph-isomorphic-sweep" Algorithm(190, concurrency=1, nodeLabels=N, relationshipTypes=T0, otherNodeLabels=N, otherRelationshipTypes=T0) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 4

# --- LDBC SNB SF0.1 Place hierarchy (City -> Country -> Continent): patterns of growing size.
SetProp(graph.source, snb:quick)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, Person, id)
CreateIndex(range, node, Place, id)
CreateIndex(range, node, TagClass, id)
CreateIndex(range, node, Tag, id)
OpenSession
{ "189-isomorphic-place" Algorithm(189, concurrency=1, nodeLabels=Place, relationshipTypes=IS_PART_OF, otherNodeLabels=Place, otherRelationshipTypes=IS_PART_OF) } : 3
{ "190-subgraph-continent" Algorithm(190, concurrency=1, nodeLabels=Place, relationshipTypes=IS_PART_OF, otherNodeLabels=Continent, otherRelationshipTypes=IS_PART_OF) } : 3
{ "190-subgraph-continent-country" Algorithm(190, concurrency=1, nodeLabels=Place, relationshipTypes=IS_PART_OF, otherNodeLabels=gql:RETURN ['Continent', 'Country'], otherRelationshipTypes=IS_PART_OF) } : 3
{ "190-subgraph-place" Algorithm(190, concurrency=1, nodeLabels=Place, relationshipTypes=IS_PART_OF, otherNodeLabels=Place, otherRelationshipTypes=IS_PART_OF) } : 3
{ "190-subgraph-continent-country-phases" AlgorithmPhases(190, computes=3, concurrency=1, nodeLabels=Place, relationshipTypes=IS_PART_OF, otherNodeLabels=gql:RETURN ['Continent', 'Country'], otherRelationshipTypes=IS_PART_OF) }
CloseSession
CloseDatabase

RepSumByNameRound
RepSumByName
