# algorithms/structure.alg - graph measures and structure tests ALG-120 to ALG-206 (rmp #128; TS-30 Suites).
#
# Purpose: what the graph measures and structure tests cost: triangles on the densest graph
# (dota-league), all-sources measures on KNOWS, closure and reduction on DAGs of
# growing size, bipartiteness on Portal BASE.
# Data: dota-league prefix and SNB KNOWS subgraph size rounds, snb, portal-base, graphalytics:dota-league.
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
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/algorithms/structure.alg
#      (I/O and durability columns are valid on persistent storage only.)
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/algorithms.alg calibrated one entry of
# each main family through Algorithm.
# Calibrated entries in this file: 120.
# Not calibrated: 121, 123, 128, 143, 194, 203, 204, 205, 206;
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

graph.source=graphalytics:dota-league:prefix(n=sizes.dota)
memory.cap=1G
batch.size=1000
concurrency=conc:1:2:4:8:16
synthetic.types=2
report.metrics=algorithm.projection.duration,algorithm.projection.peak_bytes,algorithm.compute.duration,algorithm.compute.peak_bytes,page_cache.hits,page_cache.page_faults,page_cache.evictions,page_cache.evicted_unused,store.spill_bytes
log.step=0
task.max.depth.log=1
synthetic.skew=1.0
growth.sizes.205-transitive-closure=205-transitive-closure-tagclass@71, 205-transitive-closure-place@1460, 205-transitive-closure-place-organisation@9415, 205-transitive-closure-tag-tagclass@16151
growth.sizes.206-transitive-reduction=206-transitive-reduction-tagclass@71, 206-transitive-reduction-place@1460, 206-transitive-reduction-place-organisation@9415, 206-transitive-reduction-tag-tagclass@16151
growth.sizes.204-degree-sequence=204-degree-sequence-100@100, 204-degree-sequence-1000@1000

# --- Size rounds: triangle entries (O(m^1.5)) on BFS-closed prefixes of dota-league (the densest graph, UNDIRECTED).
SetProp(graph.source, graphalytics:dota-league:prefix(n=sizes.dota))
SetProp(sizes.dota, n_dota:250:500:1000:2000)
{ "SizeRounds-dota"
    ResetSystemErase
    CreateDatabase
    BulkImport
    CreateIndex(range, node, V, id)
    OpenSession
    { "120-triangle-count-sweep" Algorithm(120, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 2
    { "121-clustering-coefficient-sweep" Algorithm(121, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 4

# --- Size rounds: all-sources measures (O(n·m)) and the dense Laplacian (O(n^2)) on random-walk subgraphs of SNB KNOWS.
SetProp(graph.source, snb:subgraph(n=sizes.knows, seed=1, types=KNOWS))
SetProp(sizes.knows, n_knows:200:400:800:1600)
{ "SizeRounds-knows"
    ResetSystemErase
    CreateDatabase
    BulkImport
    CreateIndex(range, node, Person, id)
    OpenSession
    { "123-eccentricity-sweep" Algorithm(123, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS) } : 2
    { "128-girth-sweep" Algorithm(128, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS) } : 2
    { "143-laplacian-sweep" Algorithm(143, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 4

# --- LDBC SNB: all-sources measures on KNOWS; transitive closure and reduction on DAGs of growing size; the degree-sequence test.
SetProp(graph.source, snb)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, Person, id)
CreateIndex(range, node, Place, id)
CreateIndex(range, node, TagClass, id)
CreateIndex(range, node, Tag, id)
OpenSession
{ "123-eccentricity" Algorithm(123, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS) } : 3
{ "123-eccentricity-phases" AlgorithmPhases(123, computes=2, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS) }
{ "128-girth" Algorithm(128, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS) } : 3
{ "128-girth-phases" AlgorithmPhases(128, computes=2, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS) }
{ "143-laplacian" Algorithm(143, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS) } : 3
{ "143-laplacian-phases" AlgorithmPhases(143, computes=2, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS) }
# DAG size sweep (named): TagClass 71 nodes, Place 1 460, Place+Organisation 9 415, Tag+TagClass 16 151.
{ "205-transitive-closure-tagclass" Algorithm(205, concurrency=1, nodeLabels=TagClass, relationshipTypes=IS_SUBCLASS_OF) } : 2
{ "206-transitive-reduction-tagclass" Algorithm(206, concurrency=1, nodeLabels=TagClass, relationshipTypes=IS_SUBCLASS_OF) } : 2
{ "205-transitive-closure-place" Algorithm(205, concurrency=1, nodeLabels=Place, relationshipTypes=IS_PART_OF) } : 2
{ "206-transitive-reduction-place" Algorithm(206, concurrency=1, nodeLabels=Place, relationshipTypes=IS_PART_OF) } : 2
{ "205-transitive-closure-place-organisation" Algorithm(205, concurrency=1, nodeLabels=gql:RETURN ['Place', 'Organisation'], relationshipTypes=gql:RETURN ['IS_PART_OF', 'IS_LOCATED_IN']) } : 2
{ "206-transitive-reduction-place-organisation" Algorithm(206, concurrency=1, nodeLabels=gql:RETURN ['Place', 'Organisation'], relationshipTypes=gql:RETURN ['IS_PART_OF', 'IS_LOCATED_IN']) } : 2
{ "205-transitive-closure-tag-tagclass" Algorithm(205, concurrency=1, nodeLabels=gql:RETURN ['Tag', 'TagClass'], relationshipTypes=gql:RETURN ['HAS_TYPE', 'IS_SUBCLASS_OF']) } : 2
{ "206-transitive-reduction-tag-tagclass" Algorithm(206, concurrency=1, nodeLabels=gql:RETURN ['Tag', 'TagClass'], relationshipTypes=gql:RETURN ['HAS_TYPE', 'IS_SUBCLASS_OF']) } : 2
{ "205-transitive-closure-place-phases" AlgorithmPhases(205, computes=2, concurrency=1, nodeLabels=Place, relationshipTypes=IS_PART_OF) }
{ "206-transitive-reduction-place-phases" AlgorithmPhases(206, computes=2, concurrency=1, nodeLabels=Place, relationshipTypes=IS_PART_OF) }
{ "204-degree-sequence-100" Algorithm(204, concurrency=1, nodeLabels=TagClass, relationshipTypes=IS_SUBCLASS_OF, degreeSequence=gql:RETURN [41, 9, 7, 7, 6, 6, 6, 6, 6, 5, 5, 5, 4, 4, 4, 4, 4, 4, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2]) } : 3
{ "204-degree-sequence-1000" Algorithm(204, concurrency=1, nodeLabels=TagClass, relationshipTypes=IS_SUBCLASS_OF, degreeSequence=gql:RETURN [74, 50, 41, 38, 35, 25, 23, 22, 22, 18, 17, 14, 14, 14, 14, 13, 12, 12, 12, 12, 12, 12, 11, 11, 11, 11, 11, 11, 11, 10, 10, 10, 10, 10, 10, 10, 10, 9, 9, 9, 9, 9, 9, 9, 8, 8, 8, 8, 8, 8, 8, 8, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2]) } : 3
CloseSession
CloseDatabase

# --- Portal BASE: bipartiteness of the Entity-Contract graph.
SetProp(graph.source, portal-base)
ResetSystemErase
CreateDatabase
BulkImport
OpenSession
{ "194-bipartiteness" Algorithm(194, concurrency=1, nodeLabels=gql:RETURN ['Entity', 'Contract'], relationshipTypes=gql:RETURN ['CONTRACTS', 'AWARDED_TO', 'INVITED_TO']) } : 3
{ "194-bipartiteness-phases" AlgorithmPhases(194, computes=3, concurrency=1, nodeLabels=gql:RETURN ['Entity', 'Contract'], relationshipTypes=gql:RETURN ['CONTRACTS', 'AWARDED_TO', 'INVITED_TO']) }
CloseSession
CloseDatabase

# --- dota-league (undirected, m 50 870 313, mean degree ~1 660): triangles and LCC with the Graphalytics reference; tournament test on the most edges.
SetProp(graph.source, graphalytics:dota-league)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "ConcRounds-dota"
    { "120-triangle-count" Algorithm(120, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 2
    { "121-clustering-coefficient" Algorithm(121, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 2
    { "121-clustering-coefficient-graphalytics" Algorithm(121, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, semantics=GRAPHALYTICS) } : 2
    { "121-graphalytics-lcc" GraphalyticsKernel(lcc) } : 2
    NewRound
} : 5
{ "203-tournament" Algorithm(203, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 3
{ "120-triangle-count-phases" AlgorithmPhases(120, computes=2, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) }
{ "121-clustering-coefficient-phases" AlgorithmPhases(121, computes=2, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) }
{ "121-clustering-coefficient-graphalytics-phases" AlgorithmPhases(121, computes=2, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, semantics=GRAPHALYTICS) }
{ "203-tournament-phases" AlgorithmPhases(203, computes=2, concurrency=1, nodeLabels=V, relationshipTypes=E) }

# --- Memory caps on dota-league: B* entries (disk Simple, sorter).
CloseSession
CloseDatabase
SetProp(memory.cap, cap:64M:256M:1G)
{ "CapRounds"
    OpenDatabase
    OpenSession
    { "cap-120-triangle-count" Algorithm(120, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 2
    { "cap-121-clustering-coefficient" Algorithm(121, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 2
    { "cap-203-tournament" Algorithm(203, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 3
CacheSweep(cap-120-triangle-count_2)
CacheSweep(cap-203-tournament_2)

RepSumByNameRound
RepSumByName
