# algorithms/similarity.alg - vector entries ALG-106 and ALG-107 (rmp #128; TS-30 Suites).
#
# Purpose: what K-nearest neighbours and the vector functions cost on synthetic vectors
# (no dataset of the project holds vectors).
# Data: synthetic graphs with synthetic vectors (fixed n 40 000, and size rounds).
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
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/algorithms/similarity.alg
#      (I/O and durability columns are valid on persistent storage only.)
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/algorithms.alg calibrated one entry of
# each main family through Algorithm.
# Calibrated entries in this file: none.
# Not calibrated: 106, 107; GraphalyticsKernel, GqlWrite and QueryAll runs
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

graph.source=synthetic
memory.cap=1G
batch.size=1000
concurrency=conc:1:2:4:8:16
synthetic.types=2
report.metrics=algorithm.projection.duration,algorithm.projection.peak_bytes,algorithm.compute.duration,algorithm.compute.peak_bytes,page_cache.hits,page_cache.page_faults,page_cache.evictions,page_cache.evicted_unused,store.spill_bytes
log.step=0
task.max.depth.log=1
synthetic.skew=1.0
tasks.file=similarity.tasks
tasks.per.category=50
task.repeat.count=5
source.forever=true
tasks.sample.Cosine=MATCH (a:N)-[:T0]->(b:N) RETURN a.v AS v1, b.v AS v2, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 200
tasks.sample.Pearson=MATCH (a:N)-[:T0]->(b:N) RETURN a.v AS v1, b.v AS v2, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 200
tasks.sample.Euclidean=MATCH (a:N)-[:T0]->(b:N) RETURN a.v AS v1, b.v AS v2, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 200
tasks.sample.EuclideanDistance=MATCH (a:N)-[:T0]->(b:N) RETURN a.v AS v1, b.v AS v2, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 200
tasks.sample.Jaccard=MATCH (a:N)-[:T0]->(b:N) RETURN a.v AS v1, b.v AS v2, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 200
tasks.sample.Overlap=MATCH (a:N)-[:T0]->(b:N) RETURN a.v AS v1, b.v AS v2, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 200

# --- Fixed synthetic graph (n 40 000, m 160 000) with synthetic 8-dimensional vectors n.v: ALG-106 over concurrency, ALG-107 through GQL.
SetProp(graph.source, synthetic)
SetProp(synthetic.nodes, 40000)
SetProp(synthetic.edges, 160000)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, N, id)
OpenSession
# write: synthetic 8-dimensional vector n.v on every :N (fixed-constant hash of n.id, values in [0, 1))
{ "set-vectors-N" GqlWrite(gql=MATCH (n:N) SET n.v = [((n.id * 7919 + 1) - (n.id * 7919 + 1) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 104729 + 2) - (n.id * 104729 + 2) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 1299709 + 3) - (n.id * 1299709 + 3) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 15485863 + 4) - (n.id * 15485863 + 4) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 179424673 + 5) - (n.id * 179424673 + 5) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 2147483647 + 6) - (n.id * 2147483647 + 6) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 32452843 + 7) - (n.id * 32452843 + 7) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 49979687 + 8) - (n.id * 49979687 + 8) / 1000003 * 1000003) / 1000003.0e0]) }
{ "ConcRounds-knn"
    { "106-knn" Algorithm(106, nodeLabels=N, nodeProperties=v, topK=10) } : 3
    NewRound
} : 5
{ "106-knn-phases" AlgorithmPhases(106, computes=3, concurrency=4, nodeLabels=N, nodeProperties=v, topK=10) }
# ALG-106 with each similarity metric of a list property (nodeProperties as a map literal of property to metric).
{ "106-knn-cosine" Algorithm(106, concurrency=4, nodeLabels=N, nodeProperties={v: 'COSINE'}, topK=10) } : 2
{ "106-knn-euclidean" Algorithm(106, concurrency=4, nodeLabels=N, nodeProperties={v: 'EUCLIDEAN'}, topK=10) } : 2
{ "106-knn-pearson" Algorithm(106, concurrency=4, nodeLabels=N, nodeProperties={v: 'PEARSON'}, topK=10) } : 2
{ "106-knn-jaccard" Algorithm(106, concurrency=4, nodeLabels=N, nodeProperties={v: 'JACCARD'}, topK=10) } : 2
{ "106-knn-overlap" Algorithm(106, concurrency=4, nodeLabels=N, nodeProperties={v: 'OVERLAP'}, topK=10) } : 2
# ALG-107 as Algorithm tasks (Session::run_algorithm): the vectors of one T0 edge (V1, V2).
{ "107-cosine" Algorithm(107, routine=gds.similarity.cosine, vector1="gql:MATCH (a:N)-[:T0]->(:N) RETURN a.v, a.id AS k ORDER BY k LIMIT 1", vector2="gql:MATCH (a:N)-[:T0]->(b:N) RETURN b.v, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1") } : 50
{ "107-pearson" Algorithm(107, routine=gds.similarity.pearson, vector1="gql:MATCH (a:N)-[:T0]->(:N) RETURN a.v, a.id AS k ORDER BY k LIMIT 1", vector2="gql:MATCH (a:N)-[:T0]->(b:N) RETURN b.v, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1") } : 50
{ "107-euclidean" Algorithm(107, routine=gds.similarity.euclidean, vector1="gql:MATCH (a:N)-[:T0]->(:N) RETURN a.v, a.id AS k ORDER BY k LIMIT 1", vector2="gql:MATCH (a:N)-[:T0]->(b:N) RETURN b.v, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1") } : 50
{ "107-euclideanDistance" Algorithm(107, routine=gds.similarity.euclideanDistance, vector1="gql:MATCH (a:N)-[:T0]->(:N) RETURN a.v, a.id AS k ORDER BY k LIMIT 1", vector2="gql:MATCH (a:N)-[:T0]->(b:N) RETURN b.v, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1") } : 50
{ "107-jaccard" Algorithm(107, routine=gds.similarity.jaccard, vector1="gql:MATCH (a:N)-[:T0]->(:N) RETURN a.v, a.id AS k ORDER BY k LIMIT 1", vector2="gql:MATCH (a:N)-[:T0]->(b:N) RETURN b.v, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1") } : 50
{ "107-overlap" Algorithm(107, routine=gds.similarity.overlap, vector1="gql:MATCH (a:N)-[:T0]->(:N) RETURN a.v, a.id AS k ORDER BY k LIMIT 1", vector2="gql:MATCH (a:N)-[:T0]->(b:N) RETURN b.v, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1") } : 50
# ALG-107 through GQL CALL (similarity.tasks): the per-call distribution over 50 sampled vector pairs per function x 5 repetitions.
{ "107-vector-functions" QueryAll } : 1500
CloseSession
CloseDatabase

# --- Size rounds: ALG-106 (NN-descent, empirically ~n^1.14).
SetProp(graph.source, synthetic)
SetProp(synthetic.nodes, n:5000:10000:20000:40000)
SetProp(synthetic.edges, m:20000:40000:80000:160000)
{ "SizeRounds"
    ResetSystemErase
    CreateDatabase
    BulkImport
    CreateIndex(range, node, N, id)
    OpenSession
    # write: synthetic 8-dimensional vector n.v on every :N (fixed-constant hash of n.id, values in [0, 1))
    { "set-vectors-N" GqlWrite(gql=MATCH (n:N) SET n.v = [((n.id * 7919 + 1) - (n.id * 7919 + 1) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 104729 + 2) - (n.id * 104729 + 2) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 1299709 + 3) - (n.id * 1299709 + 3) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 15485863 + 4) - (n.id * 15485863 + 4) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 179424673 + 5) - (n.id * 179424673 + 5) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 2147483647 + 6) - (n.id * 2147483647 + 6) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 32452843 + 7) - (n.id * 32452843 + 7) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 49979687 + 8) - (n.id * 49979687 + 8) / 1000003 * 1000003) / 1000003.0e0]) }
    { "106-knn-sweep" Algorithm(106, concurrency=4, nodeLabels=N, nodeProperties=v, topK=10) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 4

RepSumByNameRound
RepSumByName
