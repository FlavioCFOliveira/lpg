# algorithms/traversal.alg - traversal entries ALG-001, 002, 003, 004, 006, 007, 008, 009, 011 (rmp #128; TS-30 Suites).
#
# Purpose: what each traversal entry costs on a large directed graph (wiki-Talk), on the
# social graph (KNOWS) and on a DAG (REPLY_OF).
# Data: wiki-Talk prefix size rounds (ALG-011), snb (KNOWS, REPLY_OF), graphalytics:wiki-Talk.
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
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/algorithms/traversal.alg
#      (I/O and durability columns are valid on persistent storage only.)
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/algorithms.alg calibrated one entry of
# each main family through Algorithm.
# Calibrated entries in this file: 034.
# Not calibrated: 001, 002, 003, 004, 006, 007, 008, 009, 011;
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

graph.source=graphalytics:wiki-Talk:prefix(n=sizes.wt)
memory.cap=1G
batch.size=1000
concurrency=conc:1:2:4:8:16
synthetic.types=2
report.metrics=algorithm.projection.duration,algorithm.projection.peak_bytes,algorithm.compute.duration,algorithm.compute.peak_bytes,page_cache.hits,page_cache.page_faults,page_cache.evictions,page_cache.evicted_unused,store.spill_bytes
log.step=0
task.max.depth.log=1
synthetic.skew=1.0

# --- Size rounds: ALG-011 on BFS-closed prefixes of wiki-Talk (worst case O(n^2), petgraph dominators.rs:172).
SetProp(graph.source, graphalytics:wiki-Talk:prefix(n=sizes.wt))
SetProp(sizes.wt, n_wt:1000:5000:20000:80000)
{ "SizeRounds-wt"
    ResetSystemErase
    CreateDatabase
    BulkImport
    CreateIndex(range, node, V, id)
    OpenSession
    { "011-dominators-sweep" Algorithm(011, concurrency=1, nodeLabels=V, relationshipTypes=E, sourceNode=gql:MATCH (n:V {id: 2}) RETURN n) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 4

# --- LDBC SNB: ALG-004 on KNOWS (social), ALG-007 on REPLY_OF (a DAG).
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
    { "007-topological-sort" Algorithm(007, nodeLabels=gql:RETURN ['Comment', 'Post'], relationshipTypes=REPLY_OF) } : 3
    { "007-topological-sort-maxdist" Algorithm(007, nodeLabels=gql:RETURN ['Comment', 'Post'], relationshipTypes=REPLY_OF, computeMaxDistanceFromSource=true) } : 3
    NewRound
} : 5
{ "004-path-expand-hops2" Algorithm(004, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS, start="gql:MATCH (p:Person) RETURN p, p.id AS k ORDER BY k LIMIT 1", relationships=KNOWS>, labels=gql:RETURN [], minHops=1, maxHops=2) } : 3
{ "004-path-expand-hops3" Algorithm(004, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS, start="gql:MATCH (p:Person) RETURN p, p.id AS k ORDER BY k LIMIT 1", relationships=KNOWS>, labels=gql:RETURN [], minHops=1, maxHops=3) } : 3
{ "004-path-expand-hops4" Algorithm(004, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS, start="gql:MATCH (p:Person) RETURN p, p.id AS k ORDER BY k LIMIT 1", relationships=KNOWS>, labels=gql:RETURN [], minHops=1, maxHops=4) } : 3
{ "004-subgraph-nodes" Algorithm(004, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS, routine=gds.pathSubgraphNodes.stream, startNode="gql:MATCH (p:Person) RETURN p, p.id AS k ORDER BY k LIMIT 1", maxHops=3) } : 3
{ "004-subgraph-all" Algorithm(004, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS, routine=gds.pathSubgraphAll.stream, startNode="gql:MATCH (p:Person) RETURN p, p.id AS k ORDER BY k LIMIT 1", maxHops=3) } : 3
{ "004-path-expand-hops3-phases" AlgorithmPhases(004, computes=3, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS, start="gql:MATCH (p:Person) RETURN p, p.id AS k ORDER BY k LIMIT 1", relationships=KNOWS>, labels=gql:RETURN [], minHops=1, maxHops=3) }
{ "007-topological-sort-phases" AlgorithmPhases(007, computes=3, concurrency=4, nodeLabels=gql:RETURN ['Comment', 'Post'], relationshipTypes=REPLY_OF) }
CloseSession
CloseDatabase

# --- wiki-Talk (directed, unweighted): ALG-001, 002, 003, 006, 008, 009, 011.
SetProp(graph.source, graphalytics:wiki-Talk)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "wt-project-natural" AlgorithmProject(034, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 3
{ "ConcRounds-wt"
    { "001-bfs" Algorithm(001, nodeLabels=V, relationshipTypes=E, sourceNode=gql:MATCH (n:V {id: 2}) RETURN n) } : 2
    { "006-random-walk" Algorithm(006, nodeLabels=V, relationshipTypes=E, walksPerNode=1, walkLength=10) } : 2
    NewRound
} : 5
{ "002-dfs" Algorithm(002, concurrency=1, nodeLabels=V, relationshipTypes=E, sourceNode=gql:MATCH (n:V {id: 2}) RETURN n) } : 3
{ "003-at-hop" Algorithm(003, concurrency=1, nodeLabels=V, relationshipTypes=E, arg.node=gql:MATCH (n:V {id: 2}) RETURN n, arg.rel_type=gql:RETURN ['E'], arg.distance=2) } : 3
{ "003-by-hop" Algorithm(003, concurrency=1, nodeLabels=V, relationshipTypes=E, routine=neighbors.by_hop, arg.node=gql:MATCH (n:V {id: 2}) RETURN n, arg.rel_type=gql:RETURN ['E'], arg.distance=2) } : 3
{ "008-descendants" Algorithm(008, concurrency=1, nodeLabels=V, relationshipTypes=E, routine=graph_util.descendants, arg.node=gql:MATCH (n:V {id: 2}) RETURN n) } : 3
{ "008-ancestors" Algorithm(008, concurrency=1, nodeLabels=V, relationshipTypes=E, arg.node="gql:MATCH (n:V) RETURN n, n.id AS k ORDER BY k DESC LIMIT 1") } : 3
{ "009-has-path" Algorithm(009, concurrency=1, nodeLabels=V, relationshipTypes=E, sourceNode=gql:MATCH (n:V {id: 2}) RETURN n, targetNode="gql:MATCH (n:V) RETURN n, n.id AS k ORDER BY k DESC LIMIT 1") } : 3
{ "011-dominators" Algorithm(011, concurrency=1, nodeLabels=V, relationshipTypes=E, sourceNode=gql:MATCH (n:V {id: 2}) RETURN n) } : 3
{ "001-bfs-phases" AlgorithmPhases(001, computes=3, concurrency=4, nodeLabels=V, relationshipTypes=E, sourceNode=gql:MATCH (n:V {id: 2}) RETURN n) }
{ "006-random-walk-phases" AlgorithmPhases(006, computes=3, concurrency=4, nodeLabels=V, relationshipTypes=E, walksPerNode=1, walkLength=10) }
{ "002-dfs-phases" AlgorithmPhases(002, computes=3, concurrency=1, nodeLabels=V, relationshipTypes=E, sourceNode=gql:MATCH (n:V {id: 2}) RETURN n) }
{ "003-at-hop-phases" AlgorithmPhases(003, computes=3, concurrency=1, nodeLabels=V, relationshipTypes=E, arg.node=gql:MATCH (n:V {id: 2}) RETURN n, arg.rel_type=gql:RETURN ['E'], arg.distance=2) }
{ "003-by-hop-phases" AlgorithmPhases(003, computes=3, concurrency=1, nodeLabels=V, relationshipTypes=E, routine=neighbors.by_hop, arg.node=gql:MATCH (n:V {id: 2}) RETURN n, arg.rel_type=gql:RETURN ['E'], arg.distance=2) }
{ "008-descendants-phases" AlgorithmPhases(008, computes=3, concurrency=1, nodeLabels=V, relationshipTypes=E, routine=graph_util.descendants, arg.node=gql:MATCH (n:V {id: 2}) RETURN n) }
{ "008-ancestors-phases" AlgorithmPhases(008, computes=3, concurrency=1, nodeLabels=V, relationshipTypes=E, arg.node="gql:MATCH (n:V) RETURN n, n.id AS k ORDER BY k DESC LIMIT 1") }
{ "009-has-path-phases" AlgorithmPhases(009, computes=3, concurrency=1, nodeLabels=V, relationshipTypes=E, sourceNode=gql:MATCH (n:V {id: 2}) RETURN n, targetNode="gql:MATCH (n:V) RETURN n, n.id AS k ORDER BY k DESC LIMIT 1") }
{ "011-dominators-phases" AlgorithmPhases(011, computes=3, concurrency=1, nodeLabels=V, relationshipTypes=E, sourceNode=gql:MATCH (n:V {id: 2}) RETURN n) }

# --- Memory caps on wiki-Talk: B and B* entries under a falling cap (refusals 51N72/51N73 are findings).
CloseSession
CloseDatabase
SetProp(memory.cap, cap:64M:256M:1G)
{ "CapRounds"
    OpenDatabase
    OpenSession
    { "cap-001-bfs" Algorithm(001, concurrency=4, nodeLabels=V, relationshipTypes=E, sourceNode=gql:MATCH (n:V {id: 2}) RETURN n) } : 2
    { "cap-006-random-walk" Algorithm(006, concurrency=4, nodeLabels=V, relationshipTypes=E, walksPerNode=1, walkLength=10) } : 2
    { "cap-009-has-path" Algorithm(009, concurrency=1, nodeLabels=V, relationshipTypes=E, sourceNode=gql:MATCH (n:V {id: 2}) RETURN n, targetNode="gql:MATCH (n:V) RETURN n, n.id AS k ORDER BY k DESC LIMIT 1") } : 2
    { "cap-011-dominators" Algorithm(011, concurrency=1, nodeLabels=V, relationshipTypes=E, sourceNode=gql:MATCH (n:V {id: 2}) RETURN n) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 3
CacheSweep(cap-001-bfs_2)
CacheSweep(cap-011-dominators_2)

RepSumByNameRound
RepSumByName
