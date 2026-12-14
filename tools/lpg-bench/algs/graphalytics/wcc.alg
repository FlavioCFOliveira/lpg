# graphalytics/wcc.alg - the Graphalytics WCC kernel (rmp #127; TS-30 Suites).
#
# Purpose: what lpg's WCC costs on a Graphalytics graph, cold and warm, its
# projection build against its computation, its scaling over concurrency,
# and its behaviour when the memory cap is below its projection.
# Kernel: weakly connected components: ALG-083 gds.wcc.stream.
# Pattern: LDBC Graphalytics (one run per graph and kernel, the reference
# output checked by the kernel's rule; ldbc_graphalytics_docs @ c0f8927,
# tex/definition.tex:463-467, Apache-2.0) and Lucene conf/*.alg rounds @
# 3d903e3, Apache-2.0. The calls and parameters are sprint 9's (rmp #111).
#
# Graph: one per run, graph.source=graphalytics:<graph>, a graph whose
# .properties lists wcc: the small official graphs of the quick tier, then
# wiki-Talk, kgs and dota-league once on persistent storage (load.alg names
# them): at graph.scale=dev (default) their BFS-closed prefixes, compared
# with the reference output only where it holds; at --set graph.scale=full
# the whole graphs (rmp #211). Parameters come from the graph's .properties in the dataset cache.
# Load: BulkImport. "WCCCold" after EvictOsCache (round 1, concurrency 1),
# then Warm.
# Rounds 1-5 ("Conc"): concurrency 1, 2, 4, 8, 16: "WCC" (one CALL, checked
# vertex by vertex), "WCCProject" (the projection build alone,
# AlgorithmProject) and "WCCPhases" (one projection, 3 computations,
# AlgorithmPhases).
# Rounds 6-7 ("LowCap"): memory.cap 4M, then 16M (by-round values are taken
# at the round number modulo their count, so the list reads 16M:4M; below the projection of
# the three large graphs: rmp #111 TEST 1524 measured guarded peaks of 3.7 to
# 842 MB there; the small graphs fit), "WCCLowCap"; a refusal (51N72) is
# reported, not hidden.
#
# Metrics to read: elapsedSec and rec/s (result rows) per round; the phase
# split (algorithm.projection.duration and .peak_bytes against
# algorithm.compute.duration and .peak_bytes; phase.* of "WCCPhases");
# speedup, efficiency and Karp-Flatt serial fraction of "WCC" over the
# concurrency rounds; cores used and off-CPU share; heap peak and bytes per
# vertex; store.spill_bytes and the cache verdict under "LowCap" and the
# CacheSweep of "WCCLowCap"; hot spots with --profile cpu or heap.
#
# Checks: every "WCC" run compares its result per vertex with the
# graph's reference output by the equivalence (same partition) rule (rmp #111 TEST 1568: every
# kernel matches on every graph that lists it) and records the result's
# digest per graph and kernel, equal at every concurrency and round;
# "WCCProject" and "WCCPhases" record the checksum of their configuration.
#
# Run: LPG_BENCH_WORK_DIR=<dir> lpg-bench run algs/graphalytics/wcc.alg --set graph.source=graphalytics:<graph>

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
{ "WCCCold" GraphalyticsKernel(wcc) }
Warm

{ "Conc"
    { "WCC" GraphalyticsKernel(wcc) } : 3
    { "WCCProject" GraphalyticsKernel(wcc, project) } : 3
    { "WCCPhases" GraphalyticsKernel(wcc, phases=3) }
    NewRound
} : 5

CloseDatabase
SetProp(memory.cap, cap:16M:4M)
{ "LowCap"
    OpenDatabase
    { "WCCLowCap" GraphalyticsKernel(wcc) } : 2
    CloseDatabase
    NewRound
} : 2

CacheSweep(WCCLowCap_2)
RepSumByNameRound
RepSumByName
