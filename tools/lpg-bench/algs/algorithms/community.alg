# algorithms/community.alg - community and clustering entries ALG-061 to ALG-082 (rmp #128; TS-30 Suites).
#
# Purpose: what each community and clustering entry costs on the weighted undirected kgs,
# spectral clustering on KNOWS, and the vector entries on synthetic vectors.
# Data: synthetic (fixed n 10 000, and size rounds), snb:quick (KNOWS), graphalytics:kgs.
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
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/algorithms/community.alg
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

# --- Fixed synthetic graph (n 10 000, m 40 000) with synthetic vectors: ALG-080, 081 over concurrency.
SetProp(graph.source, synthetic)
SetProp(synthetic.nodes, 10000)
SetProp(synthetic.edges, 40000)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, N, id)
OpenSession
# prep: synthetic 8-dimensional vector n.v on every :N (fixed-constant hash of n.id, values in [0, 1))
{ "prep-vectors-N" -Algorithm(204, concurrency=1, nodeLabels=Prep, degreeSequence=gql:MATCH (n:N) SET n.v = [MOD(n.id * 7919 + 1, 1000003) / 1000003.0, MOD(n.id * 104729 + 2, 1000003) / 1000003.0, MOD(n.id * 1299709 + 3, 1000003) / 1000003.0, MOD(n.id * 15485863 + 4, 1000003) / 1000003.0, MOD(n.id * 179424673 + 5, 1000003) / 1000003.0, MOD(n.id * 2147483647 + 6, 1000003) / 1000003.0, MOD(n.id * 32452843 + 7, 1000003) / 1000003.0, MOD(n.id * 49979687 + 8, 1000003) / 1000003.0] RETURN [1, 1] AS d) }
{ "ConcRounds-vectors"
    { "080-kmeans" Algorithm(080, nodeLabels=N, nodeProperty=v, k=10) } : 3
    { "081-hdbscan" Algorithm(081, nodeLabels=N, nodeProperty=v) } : 3
    NewRound
} : 5
{ "080-kmeans-phases" AlgorithmPhases(080, computes=3, concurrency=4, nodeLabels=N, nodeProperty=v, k=10) }
{ "081-hdbscan-phases" AlgorithmPhases(081, computes=3, concurrency=4, nodeLabels=N, nodeProperty=v) }
CloseSession
CloseDatabase

# --- Size rounds: dense spectral entries (O(n^3)) and HDBSCAN (O(N^2 d)).
SetProp(graph.source, synthetic)
SetProp(synthetic.nodes, n:250:500:1000:2000)
SetProp(synthetic.edges, m:1000:2000:4000:8000)
{ "SizeRounds"
    ResetSystemErase
    CreateDatabase
    BulkImport
    CreateIndex(range, node, N, id)
    OpenSession
    # prep: synthetic 8-dimensional vector n.v on every :N (fixed-constant hash of n.id, values in [0, 1))
    { "prep-vectors-N" -Algorithm(204, concurrency=1, nodeLabels=Prep, degreeSequence=gql:MATCH (n:N) SET n.v = [MOD(n.id * 7919 + 1, 1000003) / 1000003.0, MOD(n.id * 104729 + 2, 1000003) / 1000003.0, MOD(n.id * 1299709 + 3, 1000003) / 1000003.0, MOD(n.id * 15485863 + 4, 1000003) / 1000003.0, MOD(n.id * 179424673 + 5, 1000003) / 1000003.0, MOD(n.id * 2147483647 + 6, 1000003) / 1000003.0, MOD(n.id * 32452843 + 7, 1000003) / 1000003.0, MOD(n.id * 49979687 + 8, 1000003) / 1000003.0] RETURN [1, 1] AS d) }
    { "076-spectral-sweep" Algorithm(076, concurrency=1, nodeLabels=N, arg.num_clusters=8) } : 2
    { "077-balanced-cut-sweep" Algorithm(077, concurrency=1, nodeLabels=N, arg.num_clusters=8) } : 2
    { "081-hdbscan-sweep" Algorithm(081, concurrency=4, nodeLabels=N, nodeProperty=v) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 4

# --- LDBC SNB SF0.1 KNOWS: spectral clustering (dense N x N, class C).
SetProp(graph.source, snb:quick)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, Person, id)
CreateIndex(range, node, Place, id)
CreateIndex(range, node, TagClass, id)
CreateIndex(range, node, Tag, id)
OpenSession
{ "076-spectral" Algorithm(076, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS, arg.num_clusters=8) } : 3
{ "076-spectral-phases" AlgorithmPhases(076, computes=2, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS, arg.num_clusters=8) }
{ "077-balanced-cut" Algorithm(077, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS, arg.num_clusters=8) } : 3
{ "077-balanced-cut-phases" AlgorithmPhases(077, computes=2, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS, arg.num_clusters=8) }
CloseSession
CloseDatabase

# --- kgs (undirected, weight): modularity and label-propagation family; Graphalytics CDLP (10 iterations).
SetProp(graph.source, graphalytics:kgs)
ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, V, id)
OpenSession
{ "kgs-project-weighted" AlgorithmProject(034, concurrency=1, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight) } : 3
{ "ConcRounds-kgs"
    { "061-louvain" Algorithm(061, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight) } : 2
    { "062-leiden" Algorithm(062, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight) } : 2
    { "063-label-propagation" Algorithm(063, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight) } : 2
    { "063-label-propagation-graphalytics" Algorithm(063, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, maxIterations=10, semantics=GRAPHALYTICS) } : 2
    { "064-sllpa" Algorithm(064, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, maxIterations=10) } : 2
    { "065-modularity-optimisation" Algorithm(065, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight) } : 2
    { "078-max-k-cut" Algorithm(078, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight) } : 2
    { "063-graphalytics-cdlp" GraphalyticsKernel(cdlp) } : 2
    NewRound
} : 5
# prep: Louvain's write mode stores communityProperty 'community' for ALG-082 (measured as a write-mode run).
{ "prep-061-louvain-write" Algorithm(061, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, routine=gds.louvain.write, writeProperty=community) } : 1
{ "ConcRounds-quality"
    { "082-modularity" Algorithm(082, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, communityProperty=community) } : 3
    { "082-conductance" Algorithm(082, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, routine=gds.conductance.stream, communityProperty=community) } : 3
    NewRound
} : 5
{ "061-louvain-phases" AlgorithmPhases(061, computes=2, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight) }
{ "062-leiden-phases" AlgorithmPhases(062, computes=2, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight) }
{ "063-label-propagation-phases" AlgorithmPhases(063, computes=2, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight) }
{ "063-label-propagation-graphalytics-phases" AlgorithmPhases(063, computes=2, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, maxIterations=10, semantics=GRAPHALYTICS) }
{ "064-sllpa-phases" AlgorithmPhases(064, computes=2, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, maxIterations=10) }
{ "065-modularity-optimisation-phases" AlgorithmPhases(065, computes=2, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight) }
{ "078-max-k-cut-phases" AlgorithmPhases(078, computes=2, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight) }
{ "082-modularity-phases" AlgorithmPhases(082, computes=2, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, communityProperty=community) }
{ "082-conductance-phases" AlgorithmPhases(082, computes=2, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, routine=gds.conductance.stream, communityProperty=community) }

# --- Memory caps on kgs: the B* entries (disk Net) and ALG-082.
CloseSession
CloseDatabase
SetProp(memory.cap, cap:64M:256M:1G)
{ "CapRounds"
    OpenDatabase
    OpenSession
    { "cap-061-louvain" Algorithm(061, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight) } : 2
    { "cap-062-leiden" Algorithm(062, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight) } : 2
    { "cap-063-label-propagation" Algorithm(063, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight) } : 2
    { "cap-064-sllpa" Algorithm(064, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, maxIterations=10) } : 2
    { "cap-065-modularity-optimisation" Algorithm(065, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight) } : 2
    { "cap-078-max-k-cut" Algorithm(078, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight) } : 2
    { "cap-082-modularity" Algorithm(082, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, communityProperty=community) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 3
CacheSweep(cap-061-louvain)
CacheSweep(cap-063-label-propagation)

RepSumByNameRound
RepSumByName
