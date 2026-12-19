# algorithms/community.alg - community and clustering entries ALG-061 to ALG-082 (rmp #128; TS-30 Suites).
#
# Purpose: what each community and clustering entry costs on the weighted undirected kgs,
# spectral clustering on KNOWS, and the vector entries on synthetic vectors.
# Data: synthetic (fixed n 10 000, and size rounds of ALG-081), SNB KNOWS subgraph size rounds, snb (KNOWS), graphalytics:kgs.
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
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/algorithms/community.alg
#      (I/O and durability columns are valid on persistent storage only.)
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/algorithms.alg calibrated one entry of
# each main family through Algorithm.
# Calibrated entries in this file: 034, 063.
# Not calibrated: 061, 062, 064, 065, 076, 077, 078, 080, 081, 082;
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
# write: synthetic 8-dimensional vector n.v on every :N (fixed-constant hash of n.id, values in [0, 1))
{ "set-vectors-N" GqlWrite(gql=MATCH (n:N) SET n.v = [((n.id * 7919 + 1) - (n.id * 7919 + 1) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 104729 + 2) - (n.id * 104729 + 2) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 1299709 + 3) - (n.id * 1299709 + 3) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 15485863 + 4) - (n.id * 15485863 + 4) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 179424673 + 5) - (n.id * 179424673 + 5) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 2147483647 + 6) - (n.id * 2147483647 + 6) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 32452843 + 7) - (n.id * 32452843 + 7) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 49979687 + 8) - (n.id * 49979687 + 8) / 1000003 * 1000003) / 1000003.0e0]) }
{ "ConcRounds-vectors"
    { "080-kmeans" Algorithm(080, nodeLabels=N, nodeProperty=v, k=10) } : 3
    { "081-hdbscan" Algorithm(081, nodeLabels=N, nodeProperty=v) } : 3
    NewRound
} : 5
{ "080-kmeans-phases" AlgorithmPhases(080, computes=3, concurrency=4, nodeLabels=N, nodeProperty=v, k=10) }
{ "081-hdbscan-phases" AlgorithmPhases(081, computes=3, concurrency=4, nodeLabels=N, nodeProperty=v) }
CloseSession
CloseDatabase

# --- Size rounds: HDBSCAN (O(N^2 d)) on seeded synthetic graphs with synthetic vectors (no dataset holds vectors).
SetProp(graph.source, synthetic)
SetProp(synthetic.nodes, n:250:500:1000:2000)
SetProp(synthetic.edges, m:1000:2000:4000:8000)
{ "SizeRounds"
    ResetSystemErase
    CreateDatabase
    BulkImport
    CreateIndex(range, node, N, id)
    OpenSession
    # write: synthetic 8-dimensional vector n.v on every :N (fixed-constant hash of n.id, values in [0, 1))
    { "set-vectors-N" GqlWrite(gql=MATCH (n:N) SET n.v = [((n.id * 7919 + 1) - (n.id * 7919 + 1) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 104729 + 2) - (n.id * 104729 + 2) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 1299709 + 3) - (n.id * 1299709 + 3) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 15485863 + 4) - (n.id * 15485863 + 4) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 179424673 + 5) - (n.id * 179424673 + 5) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 2147483647 + 6) - (n.id * 2147483647 + 6) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 32452843 + 7) - (n.id * 32452843 + 7) / 1000003 * 1000003) / 1000003.0e0, ((n.id * 49979687 + 8) - (n.id * 49979687 + 8) / 1000003 * 1000003) / 1000003.0e0]) }
    { "081-hdbscan-sweep" Algorithm(081, concurrency=4, nodeLabels=N, nodeProperty=v) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 4

# --- Size rounds: dense spectral entries (O(n^3)) on random-walk subgraphs of SNB KNOWS.
SetProp(graph.source, snb:subgraph(n=sizes.knows, seed=1, types=KNOWS))
SetProp(sizes.knows, n_knows:200:400:800:1600)
{ "SizeRounds-knows"
    ResetSystemErase
    CreateDatabase
    BulkImport
    CreateIndex(range, node, Person, id)
    OpenSession
    { "076-spectral-sweep" Algorithm(076, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS, arg.num_clusters=8) } : 2
    { "077-balanced-cut-sweep" Algorithm(077, concurrency=1, nodeLabels=Person, relationshipTypes=KNOWS, arg.num_clusters=8) } : 2
    CloseSession
    CloseDatabase
    NewRound
} : 4

# --- LDBC SNB KNOWS: spectral clustering (dense N x N, class C).
SetProp(graph.source, snb)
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
# write: Louvain's write mode stores communityProperty 'community' for ALG-082 (measured as a write-mode run).
{ "061-louvain-write-community" Algorithm(061, concurrency=4, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED, relationshipWeightProperty=weight, routine=gds.louvain.write, writeProperty=community) } : 1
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
CacheSweep(cap-061-louvain_2)
CacheSweep(cap-063-label-propagation_2)

RepSumByNameRound
RepSumByName
