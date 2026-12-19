# algorithms/paths.alg - shortest and weighted path entries ALG-013 to ALG-032 (rmp #128; TS-30 Suites).
#
# Purpose: what each path entry costs: single-source and pair searches on the weighted
# undirected kgs, BFS on wiki-Talk, all-pairs and enumeration entries on KNOWS, and
# the super-linear entries over size rounds.
# Data: kgs prefix size rounds, snb (KNOWS, REPLY_OF), graphalytics:wiki-Talk, graphalytics:kgs.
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
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/algorithms/paths.alg
#      (I/O and durability columns are valid on persistent storage only.)
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/algorithms.alg calibrated one entry of
# each main family through Algorithm.
# Calibrated entries in this file: 034.
# Not calibrated: 013, 014, 015, 018, 019, 020, 021, 023, 024, 025, 026,
# 027, 028, 029, 030, 031, 032; GraphalyticsKernel, GqlWrite and QueryAll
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

graph.source=graphalytics:kgs:prefix(n=sizes.kgs)
memory.cap=1G
batch.size=1000
concurrency=conc:1:2:4:8:16
synthetic.types=2
report.metrics=algorithm.projection.duration,algorithm.projection.peak_bytes,algorithm.compute.duration,algorithm.compute.peak_bytes,page_cache.hits,page_cache.page_faults,page_cache.evictions,page_cache.evicted_unused,store.spill_bytes
log.step=0
task.max.depth.log=1
synthetic.skew=1.0

# --- Size rounds on BFS-closed prefixes of kgs (UNDIRECTED, weight): super-linear entries.
# Target: the sample's node of greatest id.
SetProp(graph.source, graphalytics:kgs:prefix(n=sizes.kgs))
SetProp(sizes.kgs, n_kgs:150:300:600:1200)
{ "SizeRounds-kgs"
    ResetSystemErase
    CreateDatabase
    BulkImport
    CreateIndex(range, node, V, id)
    OpenSession
    { "019-bellman-ford-sweep" Algorithm(019, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n) } : 2
    { "020-negative-cycle-sweep" Algorithm(020, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n) } : 2
    { "021-spfa-sweep" Algorithm(021, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n) } : 2
    { "024-johnson-sweep" Algorithm(024, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight) } : 2
    { "025-floyd-warshall-sweep" Algorithm(025, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight) } : 2
    { "026-seidel-sweep" Algorithm(026, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 2
    { "027-all-pairs-sweep" Algorithm(027, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 2
    { "029-yens-sweep" Algorithm(029, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n, targetNode="gql:MATCH (n:V) RETURN n, n.id AS k ORDER BY k DESC LIMIT 1", k=3) } : 2
    { "031-all-simple-paths-sweep" Algorithm(031, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, arg.start_node=gql:MATCH (n:V {id: 239044}) RETURN n, arg.end_node="gql:MATCH (n:V) RETURN n, n.id AS k ORDER BY k DESC LIMIT 1", arg.relationship_types=gql:RETURN ['E'], arg.max_length=3) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 4

# --- LDBC SNB: all-pairs and path-enumeration entries on KNOWS; ALG-032 on REPLY_OF.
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
    { "024-johnson" Algorithm(024, nodeLabels=Person, relationshipTypes=KNOWS, relationshipWeightProperty=creationDate) } : 3
    { "027-all-pairs" Algorithm(027, nodeLabels=Person, relationshipTypes=KNOWS) } : 3
    { "029-yens-k20" Algorithm(029, nodeLabels=Person, relationshipTypes=KNOWS, relationshipWeightProperty=creationDate, sourceNode="gql:MATCH (p:Person) RETURN p, p.id AS k ORDER BY k LIMIT 1", targetNode="gql:MATCH (p:Person) RETURN p, p.id AS k ORDER BY k DESC LIMIT 1", k=20) } : 3
    { "032-longest-path-dag" Algorithm(032, nodeLabels=gql:RETURN ['Comment', 'Post'], relationshipTypes=REPLY_OF) } : 3
    NewRound
} : 5
{ "020-negative-cycle" Algorithm(020, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS, relationshipWeightProperty=creationDate, sourceNode="gql:MATCH (p:Person) RETURN p, p.id AS k ORDER BY k LIMIT 1") } : 2
{ "025-floyd-warshall" Algorithm(025, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS, relationshipWeightProperty=creationDate) } : 2
{ "026-seidel" Algorithm(026, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS) } : 2
{ "031-all-simple-paths-L3" Algorithm(031, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS, arg.start_node="gql:MATCH (p:Person) RETURN p, p.id AS k ORDER BY k LIMIT 1", arg.end_node="gql:MATCH (p:Person) RETURN p, p.id AS k ORDER BY k DESC LIMIT 1", arg.relationship_types=gql:RETURN ['KNOWS'], arg.max_length=3) } : 2
{ "031-all-simple-paths-L4" Algorithm(031, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS, arg.start_node="gql:MATCH (p:Person) RETURN p, p.id AS k ORDER BY k LIMIT 1", arg.end_node="gql:MATCH (p:Person) RETURN p, p.id AS k ORDER BY k DESC LIMIT 1", arg.relationship_types=gql:RETURN ['KNOWS'], arg.max_length=4) } : 2
{ "031-all-simple-paths-L5" Algorithm(031, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS, arg.start_node="gql:MATCH (p:Person) RETURN p, p.id AS k ORDER BY k LIMIT 1", arg.end_node="gql:MATCH (p:Person) RETURN p, p.id AS k ORDER BY k DESC LIMIT 1", arg.relationship_types=gql:RETURN ['KNOWS'], arg.max_length=5) } : 2
{ "024-johnson-phases" AlgorithmPhases(024, computes=2, concurrency=4, nodeLabels=Person, relationshipTypes=KNOWS, relationshipWeightProperty=creationDate) }
{ "027-all-pairs-phases" AlgorithmPhases(027, computes=2, concurrency=4, nodeLabels=Person, relationshipTypes=KNOWS) }
{ "029-yens-k20-phases" AlgorithmPhases(029, computes=2, concurrency=4, nodeLabels=Person, relationshipTypes=KNOWS, relationshipWeightProperty=creationDate, sourceNode="gql:MATCH (p:Person) RETURN p, p.id AS k ORDER BY k LIMIT 1", targetNode="gql:MATCH (p:Person) RETURN p, p.id AS k ORDER BY k DESC LIMIT 1", k=20) }
{ "032-longest-path-dag-phases" AlgorithmPhases(032, computes=2, concurrency=4, nodeLabels=gql:RETURN ['Comment', 'Post'], relationshipTypes=REPLY_OF) }
{ "020-negative-cycle-phases" AlgorithmPhases(020, computes=2, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS, relationshipWeightProperty=creationDate, sourceNode="gql:MATCH (p:Person) RETURN p, p.id AS k ORDER BY k LIMIT 1") }
{ "025-floyd-warshall-phases" AlgorithmPhases(025, computes=2, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS, relationshipWeightProperty=creationDate) }
{ "026-seidel-phases" AlgorithmPhases(026, computes=2, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS) }
CloseSession
CloseDatabase

# --- wiki-Talk: ALG-013, Graphalytics BFS (source 2) checked against the reference output.
SetProp(graph.source, graphalytics:wiki-Talk)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "013-unweighted-sssp" Algorithm(013, concurrency=1, nodeLabels=V, relationshipTypes=E, sourceNode=gql:MATCH (n:V {id: 2}) RETURN n) } : 3
{ "013-unweighted-sssp-phases" AlgorithmPhases(013, computes=3, concurrency=1, nodeLabels=V, relationshipTypes=E, sourceNode=gql:MATCH (n:V {id: 2}) RETURN n) }
{ "013-graphalytics-bfs" GraphalyticsKernel(bfs) } : 3
CloseSession
CloseDatabase

# --- kgs (undirected, weight): weighted single-source and pair entries; Graphalytics SSSP (source 239044).
SetProp(graph.source, graphalytics:kgs)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "kgs-project-weighted" AlgorithmProject(034, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight) } : 3
{ "ConcRounds-kgs"
    { "019-bellman-ford" Algorithm(019, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n) } : 2
    { "023-delta-stepping" Algorithm(023, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n) } : 2
    { "029-yens-k3" Algorithm(029, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n, targetNode="gql:MATCH (n:V) RETURN n, n.id AS k ORDER BY k DESC LIMIT 1", k=3) } : 2
    NewRound
} : 5
# write: synthetic n.lat, n.lon in [0, 1e-7) degrees on every :V; the haversine bound stays below kgs's least weight 0.000135, so A*'s heuristic is admissible
{ "set-coords-astar" GqlWrite(gql=MATCH (n:V) SET n.lat = ((n.id * 7919 + 13) - (n.id * 7919 + 13) / 1000 * 1000) / 10000000000.0e0 SET n.lon = ((n.id * 104729 + 7) - (n.id * 104729 + 7) / 1000 * 1000) / 10000000000.0e0) }
{ "014-dijkstra-pair" Algorithm(014, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n, targetNode="gql:MATCH (n:V) RETURN n, n.id AS k ORDER BY k DESC LIMIT 1") } : 3
{ "014-dijkstra-sssp" Algorithm(014, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, routine=gds.allShortestPaths.dijkstra.stream, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n) } : 3
{ "015-bidirectional-dijkstra" Algorithm(015, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n, targetNode="gql:MATCH (n:V) RETURN n, n.id AS k ORDER BY k DESC LIMIT 1") } : 3
{ "018-astar" Algorithm(018, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n, targetNode="gql:MATCH (n:V) RETURN n, n.id AS k ORDER BY k DESC LIMIT 1", latitudeProperty=lat, longitudeProperty=lon) } : 3
{ "021-spfa" Algorithm(021, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n) } : 3
{ "028-all-shortest-paths-pair" Algorithm(028, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n, targetNode="gql:MATCH (n:V) RETURN n, n.id AS k ORDER BY k DESC LIMIT 1") } : 3
{ "030-kth-shortest-k3" Algorithm(030, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n, k=3) } : 3
{ "014-graphalytics-sssp" GraphalyticsKernel(sssp) } : 3
{ "019-bellman-ford-phases" AlgorithmPhases(019, computes=2, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n) }
{ "023-delta-stepping-phases" AlgorithmPhases(023, computes=2, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n) }
{ "029-yens-k3-phases" AlgorithmPhases(029, computes=2, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n, targetNode="gql:MATCH (n:V) RETURN n, n.id AS k ORDER BY k DESC LIMIT 1", k=3) }
{ "014-dijkstra-pair-phases" AlgorithmPhases(014, computes=2, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n, targetNode="gql:MATCH (n:V) RETURN n, n.id AS k ORDER BY k DESC LIMIT 1") }
{ "014-dijkstra-sssp-phases" AlgorithmPhases(014, computes=2, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, routine=gds.allShortestPaths.dijkstra.stream, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n) }
{ "015-bidirectional-dijkstra-phases" AlgorithmPhases(015, computes=2, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n, targetNode="gql:MATCH (n:V) RETURN n, n.id AS k ORDER BY k DESC LIMIT 1") }
{ "018-astar-phases" AlgorithmPhases(018, computes=2, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n, targetNode="gql:MATCH (n:V) RETURN n, n.id AS k ORDER BY k DESC LIMIT 1", latitudeProperty=lat, longitudeProperty=lon) }
{ "021-spfa-phases" AlgorithmPhases(021, computes=2, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n) }
{ "028-all-shortest-paths-pair-phases" AlgorithmPhases(028, computes=2, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n, targetNode="gql:MATCH (n:V) RETURN n, n.id AS k ORDER BY k DESC LIMIT 1") }
{ "030-kth-shortest-k3-phases" AlgorithmPhases(030, computes=2, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n, k=3) }

# --- Memory caps on kgs (n 832 247): B and B* entries.
CloseSession
CloseDatabase
SetProp(memory.cap, cap:64M:256M:1G)
{ "CapRounds"
    OpenDatabase
    OpenSession
    { "cap-014-dijkstra-sssp" Algorithm(014, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, routine=gds.allShortestPaths.dijkstra.stream, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n) } : 2
    { "cap-019-bellman-ford" Algorithm(019, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n) } : 2
    { "cap-023-delta-stepping" Algorithm(023, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n) } : 2
    { "cap-021-spfa" Algorithm(021, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n) } : 2
    { "cap-030-kth-shortest-k3" Algorithm(030, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 239044}) RETURN n, k=3) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 3
CacheSweep(cap-014-dijkstra-sssp_2)
CacheSweep(cap-023-delta-stepping_2)

RepSumByNameRound
RepSumByName
