# graphalytics/sssp.alg - the Graphalytics SSSP kernel (rmp #127; TS-30 Suites).
#
# Purpose: what lpg's SSSP costs on a Graphalytics graph, cold and warm, its
# projection build against its computation, its scaling over concurrency,
# and its behaviour when the memory cap is below its projection.
# Kernel: single-source shortest paths over the edge weight from sssp.source-vertex: ALG-014 gds.allShortestPaths.dijkstra.stream; unreachable vertices are infinity. Weighted graphs only: those whose .properties lists sssp (example-*, test-sssp-*, kgs, dota-league; not wiki-Talk).
# Pattern: LDBC Graphalytics (one run per graph and kernel, the reference
# output checked by the kernel's rule; ldbc_graphalytics_docs @ c0f8927,
# tex/definition.tex:463-467, Apache-2.0) and Lucene conf/*.alg rounds @
# 3d903e3, Apache-2.0. The calls and parameters are sprint 9's (rmp #111).
#
# Graph: one per run, graph.source=graphalytics:<graph>, a graph whose
# .properties lists sssp: the small official graphs of the quick tier, then
# wiki-Talk, kgs and dota-league once on persistent storage (load.alg names
# them): at graph.scale=dev (default) their BFS-closed prefixes, compared
# with the reference output only where it holds; at --set graph.scale=full
# the whole graphs (rmp #211). Parameters come from the graph's .properties in the dataset cache.
# Load: BulkImport. "SSSPCold" after EvictOsCache (round 1, concurrency 1),
# then Warm.
# Rounds 1-5 ("Conc"): concurrency 1, 2, 4, 8, 16: "SSSP" (one CALL, checked
# vertex by vertex), "SSSPProject" (the projection build alone,
# AlgorithmProject) and "SSSPPhases" (one projection, 3 computations,
# AlgorithmPhases).
# Rounds 6-7 ("LowCap"): memory.cap 4M, then 16M (by-round values are taken
# at the round number modulo their count, so the list reads 16M:4M; below the projection of
# the three large graphs: rmp #111 TEST 1524 measured guarded peaks of 3.7 to
# 842 MB there; the small graphs fit), "SSSPLowCap"; a refusal (51N72) is
# reported, not hidden.
#
# Metrics to read: elapsedSec and rec/s (result rows) per round; the phase
# split (algorithm.projection.duration and .peak_bytes against
# algorithm.compute.duration and .peak_bytes; phase.* of "SSSPPhases");
# speedup, efficiency and Karp-Flatt serial fraction of "SSSP" over the
# concurrency rounds; cores used and off-CPU share; heap peak and bytes per
# vertex; store.spill_bytes and the cache verdict under "LowCap" and the
# CacheSweep of "SSSPLowCap"; hot spots with --profile cpu or heap.
#
# Checks: every "SSSP" run compares its result per vertex with the
# graph's reference output by the epsilon (|r - s| <= 1e-4 |r|; two infinities match) rule (rmp #111 TEST 1568: every
# kernel matches on every graph that lists it) and records the result's
# digest per graph and kernel, equal at every concurrency and round;
# "SSSPProject" and "SSSPPhases" record the checksum of their configuration.
#
# Run: LPG_BENCH_WORK_DIR=<dir> lpg-bench run algs/graphalytics/sssp.alg --set graph.source=graphalytics:<graph>
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/graphalytics.alg calibrated its kinds of
# task.
# Calibrated kinds in this file: BulkImport, GraphalyticsKernel.
# Not calibrated: CacheSweep, EvictOsCache, Warm.
# Smallest input with a stable A/A cv (at most 5 % over 20 processes): kgs
# prefixes n=500 (956 vertices, 27 647 edges): LCC, PR, SSSP and WCC cv 0.4
# to 0.75 % (BFS and CDLP of that size ended within warmup.sec and have no
# figure); n=1000 (1 929 vertices, 69 342 edges): all six kernels 0.33 to
# 0.76 %. The development prefixes of the suite files are larger and were
# not compared A/A.
# Smallest repetition count: 3 kept runs give a cv of at most 1.4 % for
# every kernel (13 runs: warm.skip 3 + 10).

graph.source=graphalytics:example-directed
batch.size=1000
memory.cap=1G
concurrency=conc:1:2:4:8:16
report.metrics=algorithm.projection.duration,algorithm.projection.peak_bytes,algorithm.compute.duration,algorithm.compute.peak_bytes,store.spill_bytes,page_cache.hits,page_cache.page_faults
log.step=0
task.max.depth.log=1

ResetSystemErase
CreateDatabase
BulkImport
EvictOsCache
{ "SSSPCold" GraphalyticsKernel(sssp) }
Warm

{ "Conc"
    { "SSSP" GraphalyticsKernel(sssp) } : 3
    { "SSSPProject" GraphalyticsKernel(sssp, project) } : 3
    { "SSSPPhases" GraphalyticsKernel(sssp, phases=3) }
    NewRound
} : 5

CloseDatabase
SetProp(memory.cap, cap:16M:4M)
{ "LowCap"
    OpenDatabase
    { "SSSPLowCap" GraphalyticsKernel(sssp) } : 2
    CloseDatabase
    NewRound
} : 2

CacheSweep(SSSPLowCap_2)
RepSumByNameRound
RepSumByName
