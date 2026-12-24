# portal-base/algorithms.alg - graph algorithms on the procurement graph (rmp #125; TS-30 Suites).
#
# Purpose: what lpg's algorithm routines cost on the awardee co-award
# projection (WCC ALG-083, degree ALG-034, PageRank ALG-042) and on the
# entity-contract bipartite graph (bipartite matching ALG-163,
# bipartiteness ALG-194): projection build against computation, scaling
# over concurrency, and behaviour under a low memory cap.
# Pattern: Lucene conf/*.alg rounds of a setting @ 3d903e3 and luceneutil
# competitions per task @ 0617f58, Apache-2.0; the projection and checks are
# the sprint 9 suite's (rmp #109, check_algorithms).
#
# Data: portal-base: the 2025 files and the entities at graph.scale=dev
# (default), every file at --set graph.scale=full (rmp #211).
# Load: BulkImport, the digest check, the Entity key index, then
# PortalBaseCoAward: one CO_AWARDED edge per contract and pair of its
# awardees, and the label Awardee on every awardee (SET, GD02), checked
# against the oracle's co-award edges and awardees; then the oracle checks
# of the projection's algorithms and of ALG-194.
# Rounds 1-5: concurrency 1, 2, 4, 8, 16 for the parallel entries (083, 034,
# 042): "WCC", "Degree", "PageRank" (Algorithm: projection and computation
# in one CALL), "WCCProject" (AlgorithmProject: the projection build alone)
# and "PageRankPhases" (AlgorithmPhases: one projection, 5 computations).
# Then ALG-163 and ALG-194 on the CONTRACTS edges (entity -> contract; every
# other node is isolated in that projection), single-threaded entries, and
# "LowCap": WCC and PageRank reopened under memory.cap 16M (a refusal,
# 51N72, is reported, not hidden).
#
# Metrics to read: elapsedSec per name and round; the phase split
# (algorithm.projection.duration and .peak_bytes against
# algorithm.compute.duration and .peak_bytes; phase.* figures of
# AlgorithmPhases); speedup, efficiency and Karp-Flatt serial fraction over
# the concurrency rounds; cores used and off-CPU share; heap peak; the cache
# verdict; refusals in "LowCap".
#
# Checks: PortalBaseOracle(digest); PortalBaseCoAward (edges and labels
# equal the oracle's); PortalBaseOracle(coaward): components, the largest
# component, isolated awardees, the largest degree and the PageRank of the
# oracle's top 10 (relative 1e-6); PortalBaseOracle(bipartite): every
# Entity and Contract node gets a side; every Algorithm run's result
# checksum must be equal at every concurrency and round (FR-ALG-006).
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/portal-base/algorithms.alg
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/portal-base.alg calibrated its kinds of
# task.
# Calibrated kinds in this file: Algorithm(042), Algorithm(083), BulkImport,
# CreateIndex.
# Not calibrated: Algorithm(034), Algorithm(163), Algorithm(194),
# AlgorithmPhases, AlgorithmProject, PortalBaseCoAward, PortalBaseOracle.
# Smallest input with a stable A/A cv (at most 5 % over 20 processes): a
# random-walk sample of 40 000 nodes and 215 539 edges of the dev set: the
# nine aggregations of queries.tasks cv 1.3 to 3.0 %, TwoHop 4.4 %, WCC
# 0.5 %, PageRank 0.7 %; batches of 100 indexed lookups by contract id 7.0 %
# (not stable by this rule). At 10 000 nodes WCC (1.0 %) and PageRank
# (0.8 %) are stable; the queries and lookups of that size all ended within
# warmup.sec (5 s) and have no figure. The dev set itself was not compared
# A/A (one aggregation takes 1 to 3 s there).
# Smallest repetition count: 3 kept runs give a cv within 0.5 points of the
# cv from 10 (task.repeat.count 13, warm.skip 3).

graph.source=portal-base
batch.size=1000
memory.cap=256M
concurrency=conc:1:2:4:8:16
report.metrics=algorithm.projection.duration,algorithm.projection.peak_bytes,algorithm.compute.duration,algorithm.compute.peak_bytes,page_cache.hits,page_cache.page_faults,store.spill_bytes
log.step=0
task.max.depth.log=1

ResetSystemErase
CreateDatabase
BulkImport
PortalBaseOracle(digest)
CreateIndex(range, node, Entity, key)
PortalBaseCoAward
PortalBaseOracle(coaward)
PortalBaseOracle(bipartite)
OpenSession

{ "ConcRounds"
    { "WCC" Algorithm(083, nodeLabels=Awardee, relationshipTypes=CO_AWARDED, orientation=UNDIRECTED) } : 5
    { "WCCProject" AlgorithmProject(083, nodeLabels=Awardee, relationshipTypes=CO_AWARDED, orientation=UNDIRECTED) } : 5
    { "Degree" Algorithm(034, nodeLabels=Awardee, relationshipTypes=CO_AWARDED, orientation=UNDIRECTED) } : 5
    { "PageRank" Algorithm(042, nodeLabels=Awardee, relationshipTypes=CO_AWARDED, orientation=UNDIRECTED, dampingFactor=0.85, maxIterations=20, tolerance=0.0000001) } : 5
    { "PageRankPhases" AlgorithmPhases(042, computes=5, nodeLabels=Awardee, relationshipTypes=CO_AWARDED, orientation=UNDIRECTED, dampingFactor=0.85, maxIterations=20, tolerance=0.0000001) }
    NewRound
} : 5

{ "BipartiteMatching" Algorithm(163, relationshipTypes=CONTRACTS) } : 3
{ "Bipartiteness" Algorithm(194, relationshipTypes=CONTRACTS) } : 3

CloseSession
CloseDatabase
SetProp(memory.cap, 16M)
OpenDatabase
OpenSession
{ "LowCap"
    { "WCCLowCap" Algorithm(083, nodeLabels=Awardee, relationshipTypes=CO_AWARDED, orientation=UNDIRECTED) } : 3
    { "PageRankLowCap" Algorithm(042, nodeLabels=Awardee, relationshipTypes=CO_AWARDED, orientation=UNDIRECTED, dampingFactor=0.85, maxIterations=20, tolerance=0.0000001) } : 3
}
CloseSession
CloseDatabase

RepSumByNameRound
RepSumByName
