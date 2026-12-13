# algorithms/flow-kgs.alg - ALG-155 maximum flow on kgs (opt-in) (rmp #128; TS-30 Suites).
#
# Purpose: ALG-155 on kgs, isolated because its run time is not bounded in practice (below).
# Data: graphalytics:kgs.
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
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/algorithms/flow-kgs.alg
#      (I/O and durability columns are valid on persistent storage only.)

graph.source=graphalytics:kgs
memory.cap=4G
batch.size=1000
concurrency=conc:1:2:4:8:16
synthetic.types=2
report.metrics=algorithm.projection.duration,algorithm.projection.peak_bytes,algorithm.compute.duration,algorithm.compute.peak_bytes,page_cache.hits,page_cache.page_faults,page_cache.evictions,page_cache.evicted_unused,store.spill_bytes
log.step=0
task.max.depth.log=1
synthetic.skew=1.0

# --- kgs (UNDIRECTED, weight as capacity): maximum flow 239044 -> 832246 over concurrency.
# OPT-IN, read before running: lpg's push-relabel (src/algo/flow.rs:13-29, 335-421) has no gap or
# global-relabel heuristic and fills a height array over all n nodes every round (flow.rs:397); excess
# that cannot reach the sink returns to the source only after the heights pass n. On kgs (n 832 247)
# that may take a number of rounds of the order of n (inferred from the code, not measured), and
# lpg-bench has no task time limit. Run it alone and watch it; its elapsed time is the finding.
SetProp(graph.source, graphalytics:kgs)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "ConcRounds-kgs"
    { "155-max-flow-kgs" Algorithm(155, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, sourceNodes=gql:MATCH (n:V {id: 239044}) RETURN n, targetNodes=gql:MATCH (n:V {id: 832246}) RETURN n, capacityProperty=weight) } : 1
    NewRound
} : 5
{ "155-max-flow-kgs-phases" AlgorithmPhases(155, computes=1, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, sourceNodes=gql:MATCH (n:V {id: 239044}) RETURN n, targetNodes=gql:MATCH (n:V {id: 832246}) RETURN n, capacityProperty=weight) }
CloseSession
CloseDatabase

RepSumByNameRound
RepSumByName
