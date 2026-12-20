# algorithms/link-prediction.alg - node similarity and link prediction entries ALG-105, ALG-112 to ALG-117 (rmp #128; TS-30 Suites).
#
# Purpose: what node similarity costs on a bipartite (Person-Tag) and a social (KNOWS)
# graph, and what each link-prediction function costs per call.
# Data: SNB KNOWS subgraph size rounds, snb (Person-HAS_INTEREST->Tag, KNOWS).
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
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/algorithms/link-prediction.alg
#      (I/O and durability columns are valid on persistent storage only.)
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/algorithms.alg calibrated one entry of
# each main family through Algorithm.
# Calibrated entries in this file: none.
# Not calibrated: 061, 105, 112, 113, 114, 115, 116, 117;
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
tasks.file=link-prediction.tasks
tasks.per.category=20
task.repeat.count=5
source.forever=true
tasks.sample.AdamicAdar=MATCH (a:Person)-[:KNOWS]->(b:Person) RETURN a AS a, b AS b, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 200
tasks.sample.CommonNeighbors=MATCH (a:Person)-[:KNOWS]->(b:Person) RETURN a AS a, b AS b, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 200
tasks.sample.PreferentialAttachment=MATCH (a:Person)-[:KNOWS]->(b:Person) RETURN a AS a, b AS b, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 200
tasks.sample.ResourceAllocation=MATCH (a:Person)-[:KNOWS]->(b:Person) RETURN a AS a, b AS b, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 200
tasks.sample.SameCommunity=MATCH (a:Person)-[:KNOWS]->(b:Person) RETURN a AS a, b AS b, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 200
tasks.sample.TotalNeighbors=MATCH (a:Person)-[:KNOWS]->(b:Person) RETURN a AS a, b AS b, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 200

# --- Size rounds: ALG-105 (up to O(n^2) pairs) on random-walk subgraphs of SNB KNOWS.
SetProp(graph.source, snb:subgraph(n=sizes.knows, seed=1, types=KNOWS))
SetProp(sizes.knows, n_knows:200:400:800:1600)
{ "SizeRounds-knows"
    ResetSystemErase
    CreateDatabase
    BulkImport
    CreateIndex(range, node, Person, id)
    OpenSession
    { "105-node-similarity-sweep" Algorithm(105, concurrency=4, nodeLabels=Person, relationshipTypes=KNOWS) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 4

# --- LDBC SNB: node similarity on Person-HAS_INTEREST->Tag (bipartite) and KNOWS; link prediction on KNOWS pairs.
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
    { "105-node-similarity-interests" Algorithm(105, nodeLabels=gql:RETURN ['Person', 'Tag'], relationshipTypes=HAS_INTEREST) } : 3
    { "105-node-similarity-knows" Algorithm(105, nodeLabels=Person, relationshipTypes=KNOWS) } : 3
    { "105-node-similarity-filtered" Algorithm(105, nodeLabels=gql:RETURN ['Person', 'Tag'], relationshipTypes=HAS_INTEREST, routine=gds.nodeSimilarity.filtered.stream, sourceNodeFilter=Person, targetNodeFilter=Person) } : 3
    NewRound
} : 5
{ "105-node-similarity-interests-phases" AlgorithmPhases(105, computes=3, concurrency=4, nodeLabels=gql:RETURN ['Person', 'Tag'], relationshipTypes=HAS_INTEREST) }
{ "105-node-similarity-knows-phases" AlgorithmPhases(105, computes=3, concurrency=4, nodeLabels=Person, relationshipTypes=KNOWS) }
{ "105-node-similarity-filtered-phases" AlgorithmPhases(105, computes=3, concurrency=4, nodeLabels=gql:RETURN ['Person', 'Tag'], relationshipTypes=HAS_INTEREST, routine=gds.nodeSimilarity.filtered.stream, sourceNodeFilter=Person, targetNodeFilter=Person) }
# write: Louvain's write mode stores n.community on Person for gds.linkprediction.sameCommunity (ALG-116).
{ "061-louvain-write-community" Algorithm(061, concurrency=4, nodeLabels=Person, relationshipTypes=KNOWS, routine=gds.louvain.write, writeProperty=community) } : 1
# ALG-112 to 117 as Algorithm tasks (Session::run_algorithm): one KNOWS edge (PA -> PB); config relationshipQuery KNOWS, and all types.
{ "112-adamic-adar-knows" Algorithm(112, node1="gql:MATCH (a:Person)-[:KNOWS]->(:Person) RETURN a, a.id AS k ORDER BY k LIMIT 1", node2="gql:MATCH (a:Person)-[:KNOWS]->(b:Person) RETURN b, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1", config={relationshipQuery: 'KNOWS'}) } : 20
{ "112-adamic-adar-all-types" Algorithm(112, node1="gql:MATCH (a:Person)-[:KNOWS]->(:Person) RETURN a, a.id AS k ORDER BY k LIMIT 1", node2="gql:MATCH (a:Person)-[:KNOWS]->(b:Person) RETURN b, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1") } : 20
{ "113-common-neighbours-knows" Algorithm(113, node1="gql:MATCH (a:Person)-[:KNOWS]->(:Person) RETURN a, a.id AS k ORDER BY k LIMIT 1", node2="gql:MATCH (a:Person)-[:KNOWS]->(b:Person) RETURN b, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1", config={relationshipQuery: 'KNOWS'}) } : 20
{ "113-common-neighbours-all-types" Algorithm(113, node1="gql:MATCH (a:Person)-[:KNOWS]->(:Person) RETURN a, a.id AS k ORDER BY k LIMIT 1", node2="gql:MATCH (a:Person)-[:KNOWS]->(b:Person) RETURN b, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1") } : 20
{ "114-preferential-attachment-knows" Algorithm(114, node1="gql:MATCH (a:Person)-[:KNOWS]->(:Person) RETURN a, a.id AS k ORDER BY k LIMIT 1", node2="gql:MATCH (a:Person)-[:KNOWS]->(b:Person) RETURN b, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1", config={relationshipQuery: 'KNOWS'}) } : 20
{ "114-preferential-attachment-all-types" Algorithm(114, node1="gql:MATCH (a:Person)-[:KNOWS]->(:Person) RETURN a, a.id AS k ORDER BY k LIMIT 1", node2="gql:MATCH (a:Person)-[:KNOWS]->(b:Person) RETURN b, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1") } : 20
{ "115-resource-allocation-knows" Algorithm(115, node1="gql:MATCH (a:Person)-[:KNOWS]->(:Person) RETURN a, a.id AS k ORDER BY k LIMIT 1", node2="gql:MATCH (a:Person)-[:KNOWS]->(b:Person) RETURN b, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1", config={relationshipQuery: 'KNOWS'}) } : 20
{ "115-resource-allocation-all-types" Algorithm(115, node1="gql:MATCH (a:Person)-[:KNOWS]->(:Person) RETURN a, a.id AS k ORDER BY k LIMIT 1", node2="gql:MATCH (a:Person)-[:KNOWS]->(b:Person) RETURN b, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1") } : 20
{ "117-total-neighbours-knows" Algorithm(117, node1="gql:MATCH (a:Person)-[:KNOWS]->(:Person) RETURN a, a.id AS k ORDER BY k LIMIT 1", node2="gql:MATCH (a:Person)-[:KNOWS]->(b:Person) RETURN b, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1", config={relationshipQuery: 'KNOWS'}) } : 20
{ "117-total-neighbours-all-types" Algorithm(117, node1="gql:MATCH (a:Person)-[:KNOWS]->(:Person) RETURN a, a.id AS k ORDER BY k LIMIT 1", node2="gql:MATCH (a:Person)-[:KNOWS]->(b:Person) RETURN b, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1") } : 20
{ "116-same-community" Algorithm(116, node1="gql:MATCH (a:Person)-[:KNOWS]->(:Person) RETURN a, a.id AS k ORDER BY k LIMIT 1", node2="gql:MATCH (a:Person)-[:KNOWS]->(b:Person) RETURN b, a.id AS ka, b.id AS kb ORDER BY ka, kb LIMIT 1", communityProperty=community) } : 20
# ALG-112 to 117 through GQL CALL (link-prediction.tasks): the per-call distribution over 20 sampled KNOWS pairs per function x 5 repetitions (all types).
{ "112-117-link-prediction" QueryAll } : 600

# --- Memory caps on SNB: ALG-105 (top-k lists O(N·topK)).
CloseSession
CloseDatabase
SetProp(memory.cap, cap:16M:64M:256M)
{ "CapRounds"
    OpenDatabase
    OpenSession
    { "cap-105-node-similarity-interests" Algorithm(105, concurrency=4, nodeLabels=gql:RETURN ['Person', 'Tag'], relationshipTypes=HAS_INTEREST) } : 2
    { "cap-105-node-similarity-knows" Algorithm(105, concurrency=4, nodeLabels=Person, relationshipTypes=KNOWS) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 3
CacheSweep(cap-105-node-similarity-interests_2)

RepSumByNameRound
RepSumByName
