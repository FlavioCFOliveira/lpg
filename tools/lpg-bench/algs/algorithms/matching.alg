# algorithms/matching.alg - matching entries ALG-161 and ALG-163 (rmp #128; TS-30 Suites).
#
# Purpose: what the matching entries cost on KNOWS, the Portal BASE bipartite graph and kgs.
# Data: SNB KNOWS subgraph size rounds, snb (KNOWS), portal-base, graphalytics:kgs.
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
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/algorithms/matching.alg
#      (I/O and durability columns are valid on persistent storage only.)
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/algorithms.alg calibrated one entry of
# each main family through Algorithm.
# Calibrated entries in this file: none.
# Not calibrated: 161, 163; GraphalyticsKernel, GqlWrite and QueryAll runs
# where present.
# Smallest input with a stable A/A cv (at most 5 % over 20 processes): a
# wiki-Talk prefix of 2 000 vertices and 132 461 edges: sampled betweenness
# (035), label propagation (063), PageRank (042), WCC (083), k-core (093)
# and triangle count (120) cv 1.5 to 4.7 %; degree (034) 5.5 % (not stable
# by this rule). The 500-vertex prefix ended within warmup.sec and has no
# figure; the size rounds and development data of this suite were not
# compared A/A.
# Smallest repetition count: 8 runs (warm.skip 3 + 5 kept): 3 kept runs give
# a cv within 0.8 points of the cv from 5.

graph.source=snb:subgraph(n=sizes.knows, seed=1, types=KNOWS)
memory.cap=2G
batch.size=1000
concurrency=conc:1:2:4:8:16
synthetic.types=2
report.metrics=algorithm.projection.duration,algorithm.projection.peak_bytes,algorithm.compute.duration,algorithm.compute.peak_bytes,page_cache.hits,page_cache.page_faults,page_cache.evictions,page_cache.evicted_unused,store.spill_bytes
log.step=0
task.max.depth.log=1
synthetic.skew=1.0

# --- Size rounds: maximum matching (O(n^3), petgraph matching.rs:337) on random-walk subgraphs of SNB KNOWS.
SetProp(graph.source, snb:subgraph(n=sizes.knows, seed=1, types=KNOWS))
SetProp(sizes.knows, n_knows:200:400:800:1600)
{ "SizeRounds-knows"
    ResetSystemErase
    CreateDatabase
    BulkImport
    CreateIndex(range, node, Person, id)
    OpenSession
    { "161-maximum-matching-sweep" Algorithm(161, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 4

# --- LDBC SNB KNOWS: maximum and greedy matching.
SetProp(graph.source, snb)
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

# --- Portal BASE: maximum bipartite matching of the Entity-Contract graph.
SetProp(graph.source, portal-base)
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
CacheSweep(cap-161-greedy-matching-kgs_2)

RepSumByNameRound
RepSumByName
