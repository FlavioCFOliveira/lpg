# algorithms/cycles.alg - cycle entries ALG-177, ALG-180, ALG-181 (rmp #128; TS-30 Suites).
#
# Purpose: what the cycle entries cost: feedback arc set on wiki-Talk, cycle enumeration over
# size rounds of sparse graphs.
# Data: synthetic size rounds (uniform, m = n/2), graphalytics:wiki-Talk.
#
# Pattern: Lucene conf/*.alg rounds of a setting (lucene/benchmark @ 3d903e3) and
# luceneutil per-task competitions (@ 0617f58), both Apache-2.0; the study table
# with each entry's input, parameters, complexity and memory class is rmp #128's
# DECISION comments.
#
# Scale: graph.scale=dev (default) loads the development subsets (snb: SF0.1;
# portal-base: the 2025 files; graphalytics:<wiki-Talk|kgs|dota-league>: the
# BFS-closed prefix of feeds::scale::DEV_PREFIX), graph.scale=full the full data
# (snb: SF1; portal-base: every file; the whole graphs); rmp #211.
#
# Rounds: parallel entries run in a "ConcRounds" sequence over concurrency 1, 2, 4,
# 8, 16 (column conc); single-thread entries pass concurrency=1. "SizeRounds-<tag>"
# load, at each size, nested BFS-closed prefixes of a Graphalytics graph
# (graph.source=graphalytics:<graph>:prefix(n=sizes.<tag>), at most the
# development prefix, so the same graphs at both scales; rmp #211), a seeded
# random-walk subgraph sample of SNB KNOWS (graph.source=snb:subgraph(n=sizes.knows,
# ...); rmp #207), or, where an entry needs a synthetic shape or property, a
# seeded synthetic graph (columns n, m; Zipf skew synthetic.skew); the samples
# derive from the static seed, so every process loads the same graph. The panel
# fits the growth exponent over the rounds; a sweep written as named sequences
# is fitted through its property growth.sizes.<group>. Entries there pass their
# concurrency explicitly.
# "CapRounds" reopen the last dataset under the memory.cap values (column cap).
# Synthetic properties (vectors, coordinates, prizes, capacities) are written by
# a "set-*" GqlWrite statement; values are a fixed-constant hash of the node key,
# the same in every process.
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
# keys each function call by query and parameters; GqlWrite checks its counters.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/algorithms/cycles.alg
#      (I/O and durability columns are valid on persistent storage only.)
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/algorithms.alg calibrated one entry of
# each main family through Algorithm.
# Calibrated entries in this file: none.
# Not calibrated: 177, 180, 181; GraphalyticsKernel, GqlWrite and QueryAll
# runs where present.
# Smallest input with a stable A/A cv (at most 5 % over 20 processes): a
# wiki-Talk prefix of 2 000 vertices and 132 461 edges: sampled betweenness
# (035), label propagation (063), PageRank (042), WCC (083), k-core (093)
# and triangle count (120) cv 1.5 to 4.7 %; degree (034) 5.5 % (not stable
# by this rule). The 500-vertex prefix ended within warmup.sec and has no
# figure; the size rounds and development data of this suite were not
# compared A/A.
# Smallest repetition count: 8 runs (warm.skip 3 + 5 kept): 3 kept runs give
# a cv within 0.8 points of the cv from 5.

graph.source=synthetic
memory.cap=2G
batch.size=1000
concurrency=conc:1:2:4:8:16
synthetic.types=2
report.metrics=algorithm.projection.duration,algorithm.projection.peak_bytes,algorithm.compute.duration,algorithm.compute.peak_bytes,page_cache.hits,page_cache.page_faults,page_cache.evictions,page_cache.evicted_unused,store.spill_bytes
log.step=0
task.max.depth.log=1
synthetic.skew=0

# --- Size rounds, uniform (skew 0) and sparse (m = n/2): components with few independent cycles,
# as ALG-180 enumerates combinations of fundamental cycles (fails above 63 per component, cycles.rs:6).
# ALG-181 then runs on edges :C written into the same nodes: n/4 disjoint complete digraphs on 4 nodes
# (ids 4k..4k+3), each with 20 elementary circuits (sum over i = 2..4 of C(4, i)(i - 1)!), so 5n circuits
# per round: 10 000, 20 000, 40 000, 80 000 (NetworkX simple_cycles: 10 000 at n 2 000). The random edges
# held no circuit (rmp #225) and change with the run seed, so ALG-181 reads :C only (rmp #232).
SetProp(graph.source, synthetic)
SetProp(synthetic.nodes, n:2000:4000:8000:16000)
SetProp(synthetic.edges, m:1000:2000:4000:8000)
{ "SizeRounds"
    ResetSystemErase
    CreateDatabase
    BulkImport
    CreateIndex(range, node, N, id)
    OpenSession
    { "180-cycles-sweep" Algorithm(180, concurrency=1, nodeLabels=N) } : 2
    # write: edges :C from each :N to the node 1 further round its block of four ids
    { "set-circuits-k4-1" GqlWrite(gql=MATCH (a:N) MATCH (b:N {id: a.id - (a.id - a.id / 4 * 4) + ((a.id + 1) - (a.id + 1) / 4 * 4)}) INSERT (a)-[:C]->(b)) }
    # write: edges :C from each :N to the node 2 further round its block of four ids
    { "set-circuits-k4-2" GqlWrite(gql=MATCH (a:N) MATCH (b:N {id: a.id - (a.id - a.id / 4 * 4) + ((a.id + 2) - (a.id + 2) / 4 * 4)}) INSERT (a)-[:C]->(b)) }
    # write: edges :C from each :N to the node 3 further round its block of four ids
    { "set-circuits-k4-3" GqlWrite(gql=MATCH (a:N) MATCH (b:N {id: a.id - (a.id - a.id / 4 * 4) + ((a.id + 3) - (a.id + 3) / 4 * 4)}) INSERT (a)-[:C]->(b)) }
    { "181-elementary-circuits-sweep" Algorithm(181, concurrency=1, nodeLabels=N, relationshipTypes=C) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 4

# --- wiki-Talk (directed): greedy feedback arc set (petgraph DiGraph copy, n*128 + m*96 B reserved).
SetProp(graph.source, graphalytics:wiki-Talk)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "177-feedback-arc-set" Algorithm(177, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 3
{ "177-feedback-arc-set-phases" AlgorithmPhases(177, computes=2, concurrency=1, nodeLabels=V, relationshipTypes=E) }

# --- Memory caps on wiki-Talk: the class-C copy (about 788 MB).
CloseSession
CloseDatabase
SetProp(memory.cap, cap:512M:1G:2G)
{ "CapRounds"
    OpenDatabase
    OpenSession
    { "cap-177-feedback-arc-set" Algorithm(177, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 3
CacheSweep(cap-177-feedback-arc-set_2)

RepSumByNameRound
RepSumByName
