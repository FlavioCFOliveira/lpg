# algorithms/link-prediction.alg - node similarity and link prediction entries ALG-105, ALG-112 to ALG-117 (rmp #128; TS-30 Suites).
#
# Purpose: what node similarity costs on a bipartite (Person-Tag) and a social (KNOWS)
# graph, and what each link-prediction function costs per call.
# Data: synthetic size rounds, snb:quick (Person-HAS_INTEREST->Tag, KNOWS).
#
# Pattern: Lucene conf/*.alg rounds of a setting (lucene/benchmark @ 3d903e3) and
# luceneutil per-task competitions (@ 0617f58), both Apache-2.0; the study table
# with each entry's input, parameters, complexity and memory class is rmp #128's
# DECISION comments.
#
# Rounds: parallel entries run in a "ConcRounds" sequence over concurrency 1, 2, 4,
# 8, 16 (column conc); single-thread entries pass concurrency=1. "SizeRounds"
# reload a seeded synthetic graph (LPG_BENCH_SEED, Zipf skew synthetic.skew) at
# each size (columns n, m), so the panel fits the growth exponent; entries there
# pass their concurrency explicitly. "CapRounds" reopen the last dataset under the
# memory.cap values (column cap).
# Synthetic properties (vectors, coordinates, prizes, capacities) are written by
# a "prep-*" step: a gql: value of a no-op ALG-204 call on an empty projection
# (label Prep) runs the SET once; values are a fixed-constant hash of the node
# key, the same in every process (lpg-bench has no GQL statement task: rmp #128).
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
# keys each function call by query and parameters.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/algorithms/link-prediction.alg
#      (I/O and durability columns are valid on persistent storage only.)

graph.source=synthetic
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
tasks.sample.AdamicAdar=MATCH (a:Person)-[:KNOWS]->(b:Person) RETURN a AS a, b AS b ORDER BY a.id, b.id LIMIT 200
tasks.sample.CommonNeighbors=MATCH (a:Person)-[:KNOWS]->(b:Person) RETURN a AS a, b AS b ORDER BY a.id, b.id LIMIT 200
tasks.sample.PreferentialAttachment=MATCH (a:Person)-[:KNOWS]->(b:Person) RETURN a AS a, b AS b ORDER BY a.id, b.id LIMIT 200
tasks.sample.ResourceAllocation=MATCH (a:Person)-[:KNOWS]->(b:Person) RETURN a AS a, b AS b ORDER BY a.id, b.id LIMIT 200
tasks.sample.SameCommunity=MATCH (a:Person)-[:KNOWS]->(b:Person) RETURN a AS a, b AS b ORDER BY a.id, b.id LIMIT 200
tasks.sample.TotalNeighbors=MATCH (a:Person)-[:KNOWS]->(b:Person) RETURN a AS a, b AS b ORDER BY a.id, b.id LIMIT 200

# --- Size rounds: ALG-105 (up to O(n^2) pairs).
SetProp(graph.source, synthetic)
SetProp(synthetic.nodes, n:1000:2000:4000:8000)
SetProp(synthetic.edges, m:4000:8000:16000:32000)
{ "SizeRounds"
    ResetSystemErase
    CreateDatabase
    BulkImport
    CreateIndex(range, node, N, id)
    OpenSession
    { "105-node-similarity-sweep" Algorithm(105, concurrency=4, nodeLabels=N) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 4

# --- LDBC SNB SF0.1: node similarity on Person-HAS_INTEREST->Tag (bipartite) and KNOWS; link prediction on KNOWS pairs.
SetProp(graph.source, snb:quick)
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
# prep: Louvain's write mode stores n.community on Person for gds.linkprediction.sameCommunity (ALG-116).
{ "prep-061-louvain-write" Algorithm(061, concurrency=4, nodeLabels=Person, relationshipTypes=KNOWS, routine=gds.louvain.write, writeProperty=community) } : 1
# ALG-112 to 117 through GQL (link-prediction.tasks): 6 categories x 20 sampled KNOWS pairs x 5 repetitions.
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
CacheSweep(cap-105-node-similarity-interests)

RepSumByNameRound
RepSumByName
