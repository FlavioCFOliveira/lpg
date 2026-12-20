# calibration/graphalytics.alg - A/A precision and sensitivity of the
# Graphalytics suite (rmp #129; TS-30 Benchmark framework, Calibration).
#
# Purpose: the representative subset of algs/graphalytics/ that the
# calibration compares with itself over 20 process iterations and with a
# planted cost. Each kernel file takes 5 to 15 minutes per process at the
# development prefixes, so the suite cannot run 20 iterations within the
# calibration's 8-hour budget; this file runs the six kernels of the suite
# (bfs, cdlp, lcc, pr, sssp, wcc; GraphalyticsKernel, results checked by the
# Graphalytics rules on a prefix: TS-30 Feeds, Prefix samples) on prefixes
# of kgs, the weighted graph the suite uses for sssp, at the kernels'
# default concurrency 1, warm, after the BulkImport (load.alg).
#
# Rounds 1-2 ("Size"): kgs prefixes n=500 and n=1000 (nested; with their
# BFS and SSSP prefixes united, 956 vertices and 27 647 edges, and 1 929
# vertices and 69 342 edges), so that the A/A coefficient of variation can
# be read at two input sizes (minimal stable input).
# Repetitions: 13 runs of each kernel (warm.skip 3 + 10).
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench compare --baseline . algs/calibration/graphalytics.alg

graph.source=graphalytics:kgs:prefix(n=gsize)
gsize=n:500:1000
batch.size=1000
memory.cap=1G
log.step=0
task.max.depth.log=1

{ "Size"
    ResetSystemErase
    CreateDatabase
    BulkImport
    Warm
    { "BFS" GraphalyticsKernel(bfs) } : 13
    { "CDLP" GraphalyticsKernel(cdlp) } : 13
    { "LCC" GraphalyticsKernel(lcc) } : 13
    { "PR" GraphalyticsKernel(pr) } : 13
    { "SSSP" GraphalyticsKernel(sssp) } : 13
    { "WCC" GraphalyticsKernel(wcc) } : 13
    CloseDatabase
    NewRound
} : 2

RepSumByNameRound
