# algorithms/centrality.alg - centrality entries ALG-034 to ALG-059 (rmp #128; TS-30 Suites).
#
# Purpose: what each centrality entry costs: iterative ranks on wiki-Talk, exact
# all-sources centralities on KNOWS, and their growth over size rounds.
# Data: SNB KNOWS subgraph size rounds, snb (KNOWS), graphalytics:wiki-Talk.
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
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/algorithms/centrality.alg
#      (I/O and durability columns are valid on persistent storage only.)
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/algorithms.alg calibrated one entry of
# each main family through Algorithm.
# Calibrated entries in this file: 034, 035, 042.
# Not calibrated: 038, 039, 040, 041, 043, 044, 045, 059;
# GraphalyticsKernel, GqlWrite and QueryAll runs where present.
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

# --- Size rounds: the O(n·m) entries on random-walk subgraphs of SNB KNOWS (social; 1 600 takes every person with a KNOWS edge), concurrency 4.
SetProp(graph.source, snb:subgraph(n=sizes.knows, seed=1, types=KNOWS))
SetProp(sizes.knows, n_knows:200:400:800:1600)
{ "SizeRounds-knows"
    ResetSystemErase
    CreateDatabase
    BulkImport
    CreateIndex(range, node, Person, id)
    OpenSession
    { "035-betweenness-sweep" Algorithm(035, concurrency=4, nodeLabels=Person, relationshipTypes=KNOWS) } : 2
    { "038-closeness-sweep" Algorithm(038, concurrency=4, nodeLabels=Person, relationshipTypes=KNOWS) } : 2
    { "039-harmonic-sweep" Algorithm(039, concurrency=4, nodeLabels=Person, relationshipTypes=KNOWS) } : 2
    { "059-celf-sweep" Algorithm(059, concurrency=4, nodeLabels=Person, relationshipTypes=KNOWS, seedSetSize=5, monteCarloSimulations=20) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 4

# --- LDBC SNB KNOWS (social): exact all-sources centralities and CELF.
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
    { "035-betweenness" Algorithm(035, nodeLabels=Person, relationshipTypes=KNOWS) } : 3
    { "038-closeness" Algorithm(038, nodeLabels=Person, relationshipTypes=KNOWS) } : 3
    { "039-harmonic" Algorithm(039, nodeLabels=Person, relationshipTypes=KNOWS) } : 3
    { "059-celf" Algorithm(059, nodeLabels=Person, relationshipTypes=KNOWS, seedSetSize=5) } : 3
    NewRound
} : 5
{ "035-betweenness-phases" AlgorithmPhases(035, computes=3, concurrency=4, nodeLabels=Person, relationshipTypes=KNOWS) }
{ "038-closeness-phases" AlgorithmPhases(038, computes=3, concurrency=4, nodeLabels=Person, relationshipTypes=KNOWS) }
{ "039-harmonic-phases" AlgorithmPhases(039, computes=3, concurrency=4, nodeLabels=Person, relationshipTypes=KNOWS) }
{ "059-celf-phases" AlgorithmPhases(059, computes=3, concurrency=4, nodeLabels=Person, relationshipTypes=KNOWS, seedSetSize=5) }
CloseSession
CloseDatabase

# --- wiki-Talk (directed): linear and iterative centralities; Graphalytics PageRank (d 0.85, 10 iterations).
SetProp(graph.source, graphalytics:wiki-Talk)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "wt-project-natural" AlgorithmProject(034, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 3
{ "ConcRounds-wt"
    { "034-degree" Algorithm(034, nodeLabels=V, relationshipTypes=E) } : 2
    { "035-betweenness-sampled" Algorithm(035, nodeLabels=V, relationshipTypes=E, samplingSize=64, samplingSeed=0) } : 2
    { "040-eigenvector" Algorithm(040, nodeLabels=V, relationshipTypes=E) } : 2
    { "042-pagerank" Algorithm(042, nodeLabels=V, relationshipTypes=E) } : 2
    { "042-pagerank-graphalytics" Algorithm(042, nodeLabels=V, relationshipTypes=E, dampingFactor=0.85, maxIterations=10, semantics=GRAPHALYTICS) } : 2
    { "043-personalised-pagerank" Algorithm(043, nodeLabels=V, relationshipTypes=E, sourceNodes=gql:MATCH (n:V {id: 2}) RETURN n) } : 2
    { "044-articlerank" Algorithm(044, nodeLabels=V, relationshipTypes=E) } : 2
    { "045-hits" Algorithm(045, nodeLabels=V, relationshipTypes=E) } : 2
    { "042-graphalytics-pr" GraphalyticsKernel(pr) } : 2
    NewRound
} : 5
{ "041-katz" Algorithm(041, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 3
{ "034-degree-phases" AlgorithmPhases(034, computes=3, concurrency=4, nodeLabels=V, relationshipTypes=E) }
{ "035-betweenness-sampled-phases" AlgorithmPhases(035, computes=3, concurrency=4, nodeLabels=V, relationshipTypes=E, samplingSize=64, samplingSeed=0) }
{ "040-eigenvector-phases" AlgorithmPhases(040, computes=3, concurrency=4, nodeLabels=V, relationshipTypes=E) }
{ "042-pagerank-phases" AlgorithmPhases(042, computes=3, concurrency=4, nodeLabels=V, relationshipTypes=E) }
{ "042-pagerank-graphalytics-phases" AlgorithmPhases(042, computes=3, concurrency=4, nodeLabels=V, relationshipTypes=E, dampingFactor=0.85, maxIterations=10, semantics=GRAPHALYTICS) }
{ "043-personalised-pagerank-phases" AlgorithmPhases(043, computes=3, concurrency=4, nodeLabels=V, relationshipTypes=E, sourceNodes=gql:MATCH (n:V {id: 2}) RETURN n) }
{ "044-articlerank-phases" AlgorithmPhases(044, computes=3, concurrency=4, nodeLabels=V, relationshipTypes=E) }
{ "045-hits-phases" AlgorithmPhases(045, computes=3, concurrency=4, nodeLabels=V, relationshipTypes=E) }
{ "041-katz-phases" AlgorithmPhases(041, computes=3, concurrency=1, nodeLabels=V, relationshipTypes=E) }

# --- Memory caps on wiki-Talk (n 2 394 385): class B entries.
CloseSession
CloseDatabase
SetProp(memory.cap, cap:64M:256M:1G)
{ "CapRounds"
    OpenDatabase
    OpenSession
    { "cap-034-degree" Algorithm(034, concurrency=4, nodeLabels=V, relationshipTypes=E) } : 2
    { "cap-040-eigenvector" Algorithm(040, concurrency=4, nodeLabels=V, relationshipTypes=E) } : 2
    { "cap-042-pagerank" Algorithm(042, concurrency=4, nodeLabels=V, relationshipTypes=E) } : 2
    { "cap-045-hits" Algorithm(045, concurrency=4, nodeLabels=V, relationshipTypes=E) } : 2
    { "cap-041-katz" Algorithm(041, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 3
CacheSweep(cap-042-pagerank_2)
CacheSweep(cap-045-hits_2)

RepSumByNameRound
RepSumByName
