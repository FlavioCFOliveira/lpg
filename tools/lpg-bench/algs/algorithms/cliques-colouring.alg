# algorithms/cliques-colouring.alg - clique and colouring entries ALG-169 to ALG-176 (rmp #128; TS-30 Suites).
#
# Purpose: what the clique and colouring entries cost on KNOWS, kgs and over size rounds.
# Data: SNB KNOWS subgraph and kgs prefix size rounds, snb (KNOWS), graphalytics:kgs.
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
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/algorithms/cliques-colouring.alg
#      (I/O and durability columns are valid on persistent storage only.)
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/algorithms.alg calibrated one entry of
# each main family through Algorithm.
# Calibrated entries in this file: none.
# Not calibrated: 169, 171, 173, 174, 176; GraphalyticsKernel, GqlWrite and
# QueryAll runs where present.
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
memory.cap=1G
batch.size=1000
concurrency=conc:1:2:4:8:16
synthetic.types=2
report.metrics=algorithm.projection.duration,algorithm.projection.peak_bytes,algorithm.compute.duration,algorithm.compute.peak_bytes,page_cache.hits,page_cache.page_faults,page_cache.evictions,page_cache.evicted_unused,store.spill_bytes
log.step=0
task.max.depth.log=1
synthetic.skew=1.0

# --- Size rounds: clique entries (exponential worst case) on random-walk subgraphs of SNB KNOWS.
SetProp(graph.source, snb:subgraph(n=sizes.knows, seed=1, types=KNOWS))
SetProp(sizes.knows, n_knows:200:400:800:1600)
{ "SizeRounds-knows"
    ResetSystemErase
    CreateDatabase
    BulkImport
    CreateIndex(range, node, Person, id)
    OpenSession
    { "169-maximal-cliques-sweep" Algorithm(169, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS) } : 2
    { "171-clique-counting-sweep" Algorithm(171, concurrency=4, nodeLabels=Person, relationshipTypes=KNOWS) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 4

# --- Size rounds: Jones-Plassmann rounds (ALG-176) on BFS-closed prefixes of kgs (UNDIRECTED).
SetProp(graph.source, graphalytics:kgs:prefix(n=sizes.kgs))
SetProp(sizes.kgs, n_kgs:3125:6250:12500:25000)
{ "SizeRounds-kgs"
    ResetSystemErase
    CreateDatabase
    BulkImport
    CreateIndex(range, node, V, id)
    OpenSession
    { "176-k1-colouring-sweep" Algorithm(176, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 4

# --- LDBC SNB KNOWS (social): cliques.
SetProp(graph.source, snb)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, Person, id)
CreateIndex(range, node, Place, id)
CreateIndex(range, node, TagClass, id)
CreateIndex(range, node, Tag, id)
OpenSession
{ "ConcRounds-snb"
    { "171-clique-counting" Algorithm(171, nodeLabels=Person, relationshipTypes=KNOWS) } : 3
    NewRound
} : 5
{ "169-maximal-cliques" Algorithm(169, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS) } : 3
{ "169-maximal-cliques-phases" AlgorithmPhases(169, computes=3, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS) }
{ "171-clique-counting-phases" AlgorithmPhases(171, computes=3, concurrency=4, nodeLabels=Person, relationshipTypes=KNOWS) }
CloseSession
CloseDatabase

# --- kgs (U): colourings.
SetProp(graph.source, graphalytics:kgs)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "ConcRounds-kgs"
    { "176-k1-colouring" Algorithm(176, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 2
    NewRound
} : 5
{ "173-greedy-colouring" Algorithm(173, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 3
{ "173-greedy-colouring-phases" AlgorithmPhases(173, computes=2, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) }
{ "174-dsatur" Algorithm(174, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 3
{ "174-dsatur-phases" AlgorithmPhases(174, computes=2, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) }
# ALG-173 with each NetworkX strategy (arg.parameters as a map literal; matching.rs strategy_order).
{ "173-greedy-colouring-random-sequential" Algorithm(173, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, arg.parameters={strategy: 'random_sequential'}) } : 2
{ "173-greedy-colouring-smallest-last" Algorithm(173, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, arg.parameters={strategy: 'smallest_last'}) } : 2
{ "173-greedy-colouring-independent-set" Algorithm(173, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, arg.parameters={strategy: 'independent_set'}) } : 2
{ "173-greedy-colouring-connected-sequential-bfs" Algorithm(173, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, arg.parameters={strategy: 'connected_sequential_bfs'}) } : 2
{ "173-greedy-colouring-connected-sequential-dfs" Algorithm(173, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, arg.parameters={strategy: 'connected_sequential_dfs'}) } : 2
{ "173-greedy-colouring-saturation-largest-first" Algorithm(173, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, arg.parameters={strategy: 'saturation_largest_first'}) } : 2
{ "176-k1-colouring-phases" AlgorithmPhases(176, computes=2, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) }

# --- Memory caps on kgs: B* colourings and DSatur's class-C structures.
CloseSession
CloseDatabase
SetProp(memory.cap, cap:64M:256M:1G)
{ "CapRounds"
    OpenDatabase
    OpenSession
    { "cap-173-greedy-colouring" Algorithm(173, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 2
    { "cap-174-dsatur" Algorithm(174, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 2
    { "cap-176-k1-colouring" Algorithm(176, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 3
CacheSweep(cap-174-dsatur_2)

RepSumByNameRound
RepSumByName
