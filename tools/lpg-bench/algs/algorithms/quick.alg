# algorithms/quick.alg - quick tier: every entry on the small Graphalytics graphs (rmp #128; TS-30 Suites).
#
# Purpose: a fast tier that runs every entry once on graphs of at most 50 vertices, so a
# mistake in any task line shows in seconds, and checks every Graphalytics kernel
# on the 14 small graphs against its reference output.
# Data: the 14 small Graphalytics graphs (example-directed, example-undirected, test-{bfs,cdlp,lcc,pr,sssp,wcc}-{directed,undirected}).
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
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/algorithms/quick.alg
#      (I/O and durability columns are valid on persistent storage only.)
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/algorithms.alg calibrated one entry of
# each main family through Algorithm.
# Calibrated entries in this file: 034, 035, 042, 063, 083, 093, 120.
# Not calibrated: 001, 002, 003, 004, 006, 007, 008, 009, 011, 013, 014,
# 015, 018, 019, 020, 021, 023, 024, 025, 026, 027, 028, 029, 030, 031, 032,
# 038, 039, 040, 041, 043, 044, 045, 059, 061, 062, 064, 065, 076, 077, 078,
# 080, 081, 082, 084, 085, 086, 089, 090, 091, 105, 106, 107, 112, 113, 114,
# 115, 116, 117, 121, 123, 128, 143, 147, 149, 151, 153, 154, 155, 157, 161,
# 163, 169, 171, 173, 174, 176, 177, 178, 180, 181, 187, 188, 189, 190, 194,
# 203, 204, 205, 206; GraphalyticsKernel, GqlWrite and QueryAll runs where
# present.
# Smallest input with a stable A/A cv (at most 5 % over 20 processes): a
# wiki-Talk prefix of 2 000 vertices and 132 461 edges: sampled betweenness
# (035), label propagation (063), PageRank (042), WCC (083), k-core (093)
# and triangle count (120) cv 1.5 to 4.7 %; degree (034) 5.5 % (not stable
# by this rule). The 500-vertex prefix ended within warmup.sec and has no
# figure; the size rounds and development data of this suite were not
# compared A/A.
# Smallest repetition count: 8 runs (warm.skip 3 + 5 kept): 3 kept runs give
# a cv within 0.8 points of the cv from 5.

graph.source=graphalytics:example-directed
memory.cap=256M
batch.size=1000
concurrency=conc:1:2:4:8:16
synthetic.types=2
report.metrics=algorithm.projection.duration,algorithm.projection.peak_bytes,algorithm.compute.duration,algorithm.compute.peak_bytes,page_cache.hits,page_cache.page_faults,page_cache.evictions,page_cache.evicted_unused,store.spill_bytes
log.step=0
task.max.depth.log=1
synthetic.skew=1.0
tasks.file=quick.tasks
tasks.per.category=2
task.repeat.count=5
source.forever=true
tasks.sample.Cosine=MATCH (a:V)-[:E]->(b:V) RETURN a.v AS v1, b.v AS v2, a.id AS ka, b.id AS kb ORDER BY ka, kb
tasks.sample.Pearson=MATCH (a:V)-[:E]->(b:V) RETURN a.v AS v1, b.v AS v2, a.id AS ka, b.id AS kb ORDER BY ka, kb
tasks.sample.Euclidean=MATCH (a:V)-[:E]->(b:V) RETURN a.v AS v1, b.v AS v2, a.id AS ka, b.id AS kb ORDER BY ka, kb
tasks.sample.EuclideanDistance=MATCH (a:V)-[:E]->(b:V) RETURN a.v AS v1, b.v AS v2, a.id AS ka, b.id AS kb ORDER BY ka, kb
tasks.sample.Jaccard=MATCH (a:V)-[:E]->(b:V) RETURN a.v AS v1, b.v AS v2, a.id AS ka, b.id AS kb ORDER BY ka, kb
tasks.sample.Overlap=MATCH (a:V)-[:E]->(b:V) RETURN a.v AS v1, b.v AS v2, a.id AS ka, b.id AS kb ORDER BY ka, kb
tasks.sample.AdamicAdar=MATCH (a:V)-[:E]->(b:V) RETURN a AS a, b AS b, a.id AS ka, b.id AS kb ORDER BY ka, kb
tasks.sample.CommonNeighbors=MATCH (a:V)-[:E]->(b:V) RETURN a AS a, b AS b, a.id AS ka, b.id AS kb ORDER BY ka, kb
tasks.sample.PreferentialAttachment=MATCH (a:V)-[:E]->(b:V) RETURN a AS a, b AS b, a.id AS ka, b.id AS kb ORDER BY ka, kb
tasks.sample.ResourceAllocation=MATCH (a:V)-[:E]->(b:V) RETURN a AS a, b AS b, a.id AS ka, b.id AS kb ORDER BY ka, kb
tasks.sample.SameCommunity=MATCH (a:V)-[:E]->(b:V) RETURN a AS a, b AS b, a.id AS ka, b.id AS kb ORDER BY ka, kb
tasks.sample.TotalNeighbors=MATCH (a:V)-[:E]->(b:V) RETURN a AS a, b AS b, a.id AS ka, b.id AS kb ORDER BY ka, kb

# --- The 14 small Graphalytics graphs: every kernel each lists, checked against its reference output.
# example-directed
SetProp(graph.source, graphalytics:example-directed)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "quick-example-directed-bfs" GraphalyticsKernel(bfs) } : 2
{ "quick-example-directed-cdlp" GraphalyticsKernel(cdlp) } : 2
{ "quick-example-directed-lcc" GraphalyticsKernel(lcc) } : 2
{ "quick-example-directed-pr" GraphalyticsKernel(pr) } : 2
{ "quick-example-directed-sssp" GraphalyticsKernel(sssp) } : 2
{ "quick-example-directed-wcc" GraphalyticsKernel(wcc) } : 2
# every entry on example-directed (10 vertices, 17 weighted edges, with cycles); parallel entries at concurrency 1 and 4 (equal results required).
# write: synthetic 8-dimensional vector n.v on every :V (fixed-constant hash of n.id, values in [0, 1))
{ "set-vectors-V" GqlWrite(gql=MATCH (n:V) SET n.v = [((n.id * 7919 + 1) - (n.id * 7919 + 1) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 104729 + 2) - (n.id * 104729 + 2) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 1299709 + 3) - (n.id * 1299709 + 3) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 15485863 + 4) - (n.id * 15485863 + 4) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 179424673 + 5) - (n.id * 179424673 + 5) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 2147483647 + 6) - (n.id * 2147483647 + 6) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 32452843 + 7) - (n.id * 32452843 + 7) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 49979687 + 8) - (n.id * 49979687 + 8) / 1000003 * 1000003) / 1000003.0e0]) }
# write: synthetic n.lat in [-90, 90) and n.lng in [-180, 180) on every :V (fixed-constant hash of n.id)
{ "set-coords-V" GqlWrite(gql=MATCH (n:V) SET n.lat = ((n.id * 7919 + 13) - (n.id * 7919 + 13) / 180000 * 180000) / 1000.0e0 - 90.0e0 SET n.lng = ((n.id * 104729 + 7) - (n.id * 104729 + 7) / 360000 * 360000) / 1000.0e0 - 180.0e0) }
# write: synthetic node prize n.prize in 1..100 on every :V (fixed-constant hash of n.id)
{ "set-prize-V" GqlWrite(gql=MATCH (n:V) SET n.prize = ((n.id * 7919 + 3) - (n.id * 7919 + 3) / 100 * 100) + 1.0e0) }
{ "quick-061-louvain-write-community" Algorithm(061, concurrency=1, nodeLabels=V, relationshipTypes=E, routine=gds.louvain.write, writeProperty=community) } : 1
{ "quick-001-c1" Algorithm(001, concurrency=1, nodeLabels=V, relationshipTypes=E, sourceNode=gql:MATCH (n:V {id: 1}) RETURN n) } : 2
{ "quick-001-c4" Algorithm(001, concurrency=4, nodeLabels=V, relationshipTypes=E, sourceNode=gql:MATCH (n:V {id: 1}) RETURN n) } : 2
{ "quick-002" Algorithm(002, concurrency=1, nodeLabels=V, relationshipTypes=E, sourceNode=gql:MATCH (n:V {id: 1}) RETURN n) } : 2
{ "quick-003" Algorithm(003, concurrency=1, nodeLabels=V, relationshipTypes=E, arg.node=gql:MATCH (n:V {id: 1}) RETURN n, arg.rel_type=gql:RETURN ['E'], arg.distance=2) } : 2
{ "quick-004-expand" Algorithm(004, concurrency=1, nodeLabels=V, relationshipTypes=E, start=gql:MATCH (n:V {id: 1}) RETURN n, relationships=E>, labels=gql:RETURN [], minHops=1, maxHops=3) } : 2
{ "quick-004-subgraph-all" Algorithm(004, concurrency=1, nodeLabels=V, relationshipTypes=E, routine=gds.pathSubgraphAll.stream, startNode=gql:MATCH (n:V {id: 1}) RETURN n, maxHops=3) } : 2
{ "quick-006-c1" Algorithm(006, concurrency=1, nodeLabels=V, relationshipTypes=E, walksPerNode=2, walkLength=5) } : 2
{ "quick-006-c4" Algorithm(006, concurrency=4, nodeLabels=V, relationshipTypes=E, walksPerNode=2, walkLength=5) } : 2
{ "quick-008" Algorithm(008, concurrency=1, nodeLabels=V, relationshipTypes=E, routine=graph_util.descendants, arg.node=gql:MATCH (n:V {id: 1}) RETURN n) } : 2
{ "quick-009" Algorithm(009, concurrency=1, nodeLabels=V, relationshipTypes=E, sourceNode=gql:MATCH (n:V {id: 1}) RETURN n, targetNode=gql:MATCH (n:V {id: 10}) RETURN n) } : 2
{ "quick-011" Algorithm(011, concurrency=1, nodeLabels=V, relationshipTypes=E, sourceNode=gql:MATCH (n:V {id: 1}) RETURN n) } : 2
{ "quick-013" Algorithm(013, concurrency=1, nodeLabels=V, relationshipTypes=E, sourceNode=gql:MATCH (n:V {id: 1}) RETURN n) } : 2
{ "quick-014" Algorithm(014, concurrency=1, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 1}) RETURN n, targetNode=gql:MATCH (n:V {id: 10}) RETURN n) } : 2
{ "quick-015" Algorithm(015, concurrency=1, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 1}) RETURN n, targetNode=gql:MATCH (n:V {id: 10}) RETURN n) } : 2
{ "quick-018" Algorithm(018, concurrency=1, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 1}) RETURN n, targetNode=gql:MATCH (n:V {id: 10}) RETURN n, latitudeProperty=lat, longitudeProperty=lng) } : 2
{ "quick-019-c1" Algorithm(019, concurrency=1, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 1}) RETURN n) } : 2
{ "quick-019-c4" Algorithm(019, concurrency=4, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 1}) RETURN n) } : 2
{ "quick-020" Algorithm(020, concurrency=1, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 1}) RETURN n) } : 2
{ "quick-021" Algorithm(021, concurrency=1, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 1}) RETURN n) } : 2
{ "quick-023-c1" Algorithm(023, concurrency=1, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 1}) RETURN n) } : 2
{ "quick-023-c4" Algorithm(023, concurrency=4, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 1}) RETURN n) } : 2
{ "quick-024-c1" Algorithm(024, concurrency=1, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight) } : 2
{ "quick-024-c4" Algorithm(024, concurrency=4, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight) } : 2
{ "quick-025" Algorithm(025, concurrency=1, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight) } : 2
{ "quick-026" Algorithm(026, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-027-c1" Algorithm(027, concurrency=1, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight) } : 2
{ "quick-027-c4" Algorithm(027, concurrency=4, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight) } : 2
{ "quick-028" Algorithm(028, concurrency=1, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 1}) RETURN n, targetNode=gql:MATCH (n:V {id: 10}) RETURN n) } : 2
{ "quick-029-c1" Algorithm(029, concurrency=1, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 1}) RETURN n, targetNode=gql:MATCH (n:V {id: 10}) RETURN n, k=3) } : 2
{ "quick-029-c4" Algorithm(029, concurrency=4, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 1}) RETURN n, targetNode=gql:MATCH (n:V {id: 10}) RETURN n, k=3) } : 2
{ "quick-030" Algorithm(030, concurrency=1, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 1}) RETURN n, k=2) } : 2
{ "quick-031" Algorithm(031, concurrency=1, nodeLabels=V, relationshipTypes=E, arg.start_node=gql:MATCH (n:V {id: 1}) RETURN n, arg.end_node=gql:MATCH (n:V {id: 10}) RETURN n, arg.relationship_types=gql:RETURN ['E'], arg.max_length=4) } : 2
{ "quick-034-c1" Algorithm(034, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-034-c4" Algorithm(034, concurrency=4, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-035-c1" Algorithm(035, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-035-c4" Algorithm(035, concurrency=4, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-038-c1" Algorithm(038, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-038-c4" Algorithm(038, concurrency=4, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-039-c1" Algorithm(039, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-039-c4" Algorithm(039, concurrency=4, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-040-c1" Algorithm(040, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-040-c4" Algorithm(040, concurrency=4, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-041" Algorithm(041, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-042-c1" Algorithm(042, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-042-c4" Algorithm(042, concurrency=4, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-043-c1" Algorithm(043, concurrency=1, nodeLabels=V, relationshipTypes=E, sourceNodes=gql:MATCH (n:V {id: 1}) RETURN n) } : 2
{ "quick-043-c4" Algorithm(043, concurrency=4, nodeLabels=V, relationshipTypes=E, sourceNodes=gql:MATCH (n:V {id: 1}) RETURN n) } : 2
{ "quick-044-c1" Algorithm(044, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-044-c4" Algorithm(044, concurrency=4, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-045-c1" Algorithm(045, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-045-c4" Algorithm(045, concurrency=4, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-059-c1" Algorithm(059, concurrency=1, nodeLabels=V, relationshipTypes=E, seedSetSize=2) } : 2
{ "quick-059-c4" Algorithm(059, concurrency=4, nodeLabels=V, relationshipTypes=E, seedSetSize=2) } : 2
{ "quick-061-c1" Algorithm(061, concurrency=1, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight) } : 2
{ "quick-061-c4" Algorithm(061, concurrency=4, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight) } : 2
{ "quick-062-c1" Algorithm(062, concurrency=1, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight) } : 2
{ "quick-062-c4" Algorithm(062, concurrency=4, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight) } : 2
{ "quick-063-c1" Algorithm(063, concurrency=1, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight) } : 2
{ "quick-063-c4" Algorithm(063, concurrency=4, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight) } : 2
{ "quick-064-c1" Algorithm(064, concurrency=1, nodeLabels=V, relationshipTypes=E, maxIterations=5) } : 2
{ "quick-064-c4" Algorithm(064, concurrency=4, nodeLabels=V, relationshipTypes=E, maxIterations=5) } : 2
{ "quick-065-c1" Algorithm(065, concurrency=1, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight) } : 2
{ "quick-065-c4" Algorithm(065, concurrency=4, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight) } : 2
{ "quick-076" Algorithm(076, concurrency=1, nodeLabels=V, relationshipTypes=E, arg.num_clusters=2) } : 2
{ "quick-077" Algorithm(077, concurrency=1, nodeLabels=V, relationshipTypes=E, arg.num_clusters=2) } : 2
{ "quick-078-c1" Algorithm(078, concurrency=1, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight) } : 2
{ "quick-078-c4" Algorithm(078, concurrency=4, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight) } : 2
{ "quick-080-c1" Algorithm(080, concurrency=1, nodeLabels=V, relationshipTypes=E, nodeProperty=v, k=2) } : 2
{ "quick-080-c4" Algorithm(080, concurrency=4, nodeLabels=V, relationshipTypes=E, nodeProperty=v, k=2) } : 2
{ "quick-081-c1" Algorithm(081, concurrency=1, nodeLabels=V, relationshipTypes=E, nodeProperty=v, minClusterSize=2, samples=2) } : 2
{ "quick-081-c4" Algorithm(081, concurrency=4, nodeLabels=V, relationshipTypes=E, nodeProperty=v, minClusterSize=2, samples=2) } : 2
{ "quick-082-c1" Algorithm(082, concurrency=1, nodeLabels=V, relationshipTypes=E, communityProperty=community) } : 2
{ "quick-082-c4" Algorithm(082, concurrency=4, nodeLabels=V, relationshipTypes=E, communityProperty=community) } : 2
{ "quick-083-c1" Algorithm(083, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-083-c4" Algorithm(083, concurrency=4, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-084" Algorithm(084, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-085" Algorithm(085, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-086" Algorithm(086, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-089" Algorithm(089, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-090" Algorithm(090, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-091" Algorithm(091, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-093-c1" Algorithm(093, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-093-c4" Algorithm(093, concurrency=4, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-105-c1" Algorithm(105, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-105-c4" Algorithm(105, concurrency=4, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-106-c1" Algorithm(106, concurrency=1, nodeLabels=V, relationshipTypes=E, nodeProperties=v, topK=2) } : 2
{ "quick-106-c4" Algorithm(106, concurrency=4, nodeLabels=V, relationshipTypes=E, nodeProperties=v, topK=2) } : 2
{ "quick-120-c1" Algorithm(120, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-120-c4" Algorithm(120, concurrency=4, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-121-c1" Algorithm(121, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-121-c4" Algorithm(121, concurrency=4, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-123" Algorithm(123, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-128" Algorithm(128, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-143" Algorithm(143, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-147" Algorithm(147, concurrency=1, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 1}) RETURN n) } : 2
{ "quick-149" Algorithm(149, concurrency=1, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight, routine=gds.kSpanningTree.write, sourceNode=gql:MATCH (n:V {id: 1}) RETURN n, k=3, writeProperty=kst) } : 2
{ "quick-151" Algorithm(151, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) } : 2
{ "quick-153-c1" Algorithm(153, concurrency=1, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 1}) RETURN n, targetNodes=gql:RETURN [VALUE {MATCH (n:V {id: 5}) RETURN n}, VALUE {MATCH (n:V {id: 10}) RETURN n}]) } : 2
{ "quick-153-c4" Algorithm(153, concurrency=4, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight, sourceNode=gql:MATCH (n:V {id: 1}) RETURN n, targetNodes=gql:RETURN [VALUE {MATCH (n:V {id: 5}) RETURN n}, VALUE {MATCH (n:V {id: 10}) RETURN n}]) } : 2
{ "quick-154" Algorithm(154, concurrency=1, nodeLabels=V, relationshipTypes=E, relationshipWeightProperty=weight, prizeProperty=prize) } : 2
{ "quick-155-c1" Algorithm(155, concurrency=1, nodeLabels=V, relationshipTypes=E, sourceNodes=gql:MATCH (n:V {id: 1}) RETURN n, targetNodes=gql:MATCH (n:V {id: 10}) RETURN n, capacityProperty=weight) } : 2
{ "quick-155-c4" Algorithm(155, concurrency=4, nodeLabels=V, relationshipTypes=E, sourceNodes=gql:MATCH (n:V {id: 1}) RETURN n, targetNodes=gql:MATCH (n:V {id: 10}) RETURN n, capacityProperty=weight) } : 2
{ "quick-157" Algorithm(157, concurrency=1, nodeLabels=V, relationshipTypes=E, sourceNodes=gql:MATCH (n:V {id: 1}) RETURN n, targetNodes=gql:MATCH (n:V {id: 10}) RETURN n, capacityProperty=weight, costProperty=weight) } : 2
{ "quick-161" Algorithm(161, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-163" Algorithm(163, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-169" Algorithm(169, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-171-c1" Algorithm(171, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-171-c4" Algorithm(171, concurrency=4, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-173" Algorithm(173, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-174" Algorithm(174, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-176-c1" Algorithm(176, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-176-c4" Algorithm(176, concurrency=4, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-177" Algorithm(177, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-178" Algorithm(178, concurrency=1, nodeLabels=V, relationshipTypes=E, arg.element_vertexes=gql:RETURN [VALUE {MATCH (n:V {id: 1}) RETURN n}, VALUE {MATCH (n:V {id: 2}) RETURN n}, VALUE {MATCH (n:V {id: 3}) RETURN n}, VALUE {MATCH (n:V {id: 4}) RETURN n}], arg.set_vertexes=gql:RETURN [VALUE {MATCH (n:V {id: 5}) RETURN n}, VALUE {MATCH (n:V {id: 5}) RETURN n}, VALUE {MATCH (n:V {id: 6}) RETURN n}, VALUE {MATCH (n:V {id: 6}) RETURN n}]) } : 2
{ "quick-180" Algorithm(180, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-181" Algorithm(181, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-187" Algorithm(187, concurrency=1, nodeLabels=V, relationshipTypes=E, arg.points=gql:RETURN [VALUE {MATCH (n:V {id: 1}) RETURN n}, VALUE {MATCH (n:V {id: 2}) RETURN n}, VALUE {MATCH (n:V {id: 3}) RETURN n}, VALUE {MATCH (n:V {id: 4}) RETURN n}, VALUE {MATCH (n:V {id: 5}) RETURN n}, VALUE {MATCH (n:V {id: 6}) RETURN n}, VALUE {MATCH (n:V {id: 7}) RETURN n}, VALUE {MATCH (n:V {id: 8}) RETURN n}]) } : 2
{ "quick-188" Algorithm(188, concurrency=1, nodeLabels=V, relationshipTypes=E, arg.depot_node=gql:MATCH (n:V {id: 1}) RETURN n) } : 2
{ "quick-189" Algorithm(189, concurrency=1, nodeLabels=V, relationshipTypes=E, otherNodeLabels=V, otherRelationshipTypes=E) } : 2
{ "quick-190" Algorithm(190, concurrency=1, nodeLabels=V, relationshipTypes=E, otherNodeLabels=V, otherRelationshipTypes=E) } : 2
{ "quick-194" Algorithm(194, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-203" Algorithm(203, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-204" Algorithm(204, concurrency=1, nodeLabels=V, relationshipTypes=E, degreeSequence=gql:RETURN [3, 3, 2, 2, 2, 1, 1]) } : 2
# ALG-107 and 112 to 117 as Algorithm tasks (no configuration record).
{ "quick-107-cosine" Algorithm(107, routine=gds.similarity.cosine, vector1="gql:MATCH (a:V)-[:E]->(:V) RETURN a.v, a.id AS k ORDER BY k LIMIT 1", vector2="gql:MATCH (a:V)-[:E]->(b:V) RETURN b.v, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1") } : 2
{ "quick-107-pearson" Algorithm(107, routine=gds.similarity.pearson, vector1="gql:MATCH (a:V)-[:E]->(:V) RETURN a.v, a.id AS k ORDER BY k LIMIT 1", vector2="gql:MATCH (a:V)-[:E]->(b:V) RETURN b.v, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1") } : 2
{ "quick-107-euclidean" Algorithm(107, routine=gds.similarity.euclidean, vector1="gql:MATCH (a:V)-[:E]->(:V) RETURN a.v, a.id AS k ORDER BY k LIMIT 1", vector2="gql:MATCH (a:V)-[:E]->(b:V) RETURN b.v, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1") } : 2
{ "quick-107-euclideanDistance" Algorithm(107, routine=gds.similarity.euclideanDistance, vector1="gql:MATCH (a:V)-[:E]->(:V) RETURN a.v, a.id AS k ORDER BY k LIMIT 1", vector2="gql:MATCH (a:V)-[:E]->(b:V) RETURN b.v, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1") } : 2
{ "quick-107-jaccard" Algorithm(107, routine=gds.similarity.jaccard, vector1="gql:MATCH (a:V)-[:E]->(:V) RETURN a.v, a.id AS k ORDER BY k LIMIT 1", vector2="gql:MATCH (a:V)-[:E]->(b:V) RETURN b.v, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1") } : 2
{ "quick-107-overlap" Algorithm(107, routine=gds.similarity.overlap, vector1="gql:MATCH (a:V)-[:E]->(:V) RETURN a.v, a.id AS k ORDER BY k LIMIT 1", vector2="gql:MATCH (a:V)-[:E]->(b:V) RETURN b.v, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1") } : 2
{ "quick-112" Algorithm(112, node1="gql:MATCH (a:V)-[:E]->(:V) RETURN a, a.id AS k ORDER BY k LIMIT 1", node2="gql:MATCH (a:V)-[:E]->(b:V) RETURN b, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1", config={relationshipQuery: 'E'}) } : 2
{ "quick-113" Algorithm(113, node1="gql:MATCH (a:V)-[:E]->(:V) RETURN a, a.id AS k ORDER BY k LIMIT 1", node2="gql:MATCH (a:V)-[:E]->(b:V) RETURN b, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1", config={relationshipQuery: 'E'}) } : 2
{ "quick-114" Algorithm(114, node1="gql:MATCH (a:V)-[:E]->(:V) RETURN a, a.id AS k ORDER BY k LIMIT 1", node2="gql:MATCH (a:V)-[:E]->(b:V) RETURN b, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1", config={relationshipQuery: 'E'}) } : 2
{ "quick-115" Algorithm(115, node1="gql:MATCH (a:V)-[:E]->(:V) RETURN a, a.id AS k ORDER BY k LIMIT 1", node2="gql:MATCH (a:V)-[:E]->(b:V) RETURN b, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1", config={relationshipQuery: 'E'}) } : 2
{ "quick-117" Algorithm(117, node1="gql:MATCH (a:V)-[:E]->(:V) RETURN a, a.id AS k ORDER BY k LIMIT 1", node2="gql:MATCH (a:V)-[:E]->(b:V) RETURN b, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1", config={relationshipQuery: 'E'}) } : 2
{ "quick-116" Algorithm(116, node1="gql:MATCH (a:V)-[:E]->(:V) RETURN a, a.id AS k ORDER BY k LIMIT 1", node2="gql:MATCH (a:V)-[:E]->(b:V) RETURN b, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1") } : 2
# ALG-107 and 112 to 117 through GQL CALL over sampled edges (quick.tasks).
{ "quick-functions" QueryAll } : 120
CloseSession
CloseDatabase
# example-undirected
SetProp(graph.source, graphalytics:example-undirected)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "quick-example-undirected-bfs" GraphalyticsKernel(bfs) } : 2
{ "quick-example-undirected-cdlp" GraphalyticsKernel(cdlp) } : 2
{ "quick-example-undirected-lcc" GraphalyticsKernel(lcc) } : 2
{ "quick-example-undirected-pr" GraphalyticsKernel(pr) } : 2
{ "quick-example-undirected-sssp" GraphalyticsKernel(sssp) } : 2
{ "quick-example-undirected-wcc" GraphalyticsKernel(wcc) } : 2
# the DAG entries on example-undirected read NATURAL (every edge u -> v with u < v: acyclic).
{ "quick-007-c1" Algorithm(007, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-007-c4" Algorithm(007, concurrency=4, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-032-c1" Algorithm(032, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-032-c4" Algorithm(032, concurrency=4, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-205" Algorithm(205, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
{ "quick-206" Algorithm(206, concurrency=1, nodeLabels=V, relationshipTypes=E) } : 2
CloseSession
CloseDatabase
# test-bfs-directed
SetProp(graph.source, graphalytics:test-bfs-directed)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "quick-test-bfs-directed-bfs" GraphalyticsKernel(bfs) } : 2
CloseSession
CloseDatabase
# test-bfs-undirected
SetProp(graph.source, graphalytics:test-bfs-undirected)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "quick-test-bfs-undirected-bfs" GraphalyticsKernel(bfs) } : 2
CloseSession
CloseDatabase
# test-cdlp-directed
SetProp(graph.source, graphalytics:test-cdlp-directed)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "quick-test-cdlp-directed-cdlp" GraphalyticsKernel(cdlp) } : 2
CloseSession
CloseDatabase
# test-cdlp-undirected
SetProp(graph.source, graphalytics:test-cdlp-undirected)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "quick-test-cdlp-undirected-cdlp" GraphalyticsKernel(cdlp) } : 2
CloseSession
CloseDatabase
# test-lcc-directed
SetProp(graph.source, graphalytics:test-lcc-directed)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "quick-test-lcc-directed-lcc" GraphalyticsKernel(lcc) } : 2
CloseSession
CloseDatabase
# test-lcc-undirected
SetProp(graph.source, graphalytics:test-lcc-undirected)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "quick-test-lcc-undirected-lcc" GraphalyticsKernel(lcc) } : 2
CloseSession
CloseDatabase
# test-pr-directed
SetProp(graph.source, graphalytics:test-pr-directed)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "quick-test-pr-directed-pr" GraphalyticsKernel(pr) } : 2
CloseSession
CloseDatabase
# test-pr-undirected
SetProp(graph.source, graphalytics:test-pr-undirected)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "quick-test-pr-undirected-pr" GraphalyticsKernel(pr) } : 2
CloseSession
CloseDatabase
# test-sssp-directed
SetProp(graph.source, graphalytics:test-sssp-directed)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "quick-test-sssp-directed-sssp" GraphalyticsKernel(sssp) } : 2
CloseSession
CloseDatabase
# test-sssp-undirected
SetProp(graph.source, graphalytics:test-sssp-undirected)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "quick-test-sssp-undirected-sssp" GraphalyticsKernel(sssp) } : 2
CloseSession
CloseDatabase
# test-wcc-directed
SetProp(graph.source, graphalytics:test-wcc-directed)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "quick-test-wcc-directed-wcc" GraphalyticsKernel(wcc) } : 2
CloseSession
CloseDatabase
# test-wcc-undirected
SetProp(graph.source, graphalytics:test-wcc-undirected)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "quick-test-wcc-undirected-wcc" GraphalyticsKernel(wcc) } : 2
CloseSession
CloseDatabase

RepSumByNameRound
RepSumByName
