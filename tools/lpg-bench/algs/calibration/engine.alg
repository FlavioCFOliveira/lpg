# calibration/engine.alg - A/A precision and sensitivity of the engine suite
# (rmp #129; TS-30 Benchmark framework, Calibration).
#
# Purpose: the representative subset of algs/engine/ that the calibration
# compares with itself over 20 process iterations (lpg-bench compare
# without --candidate) and with a planted cost (planted.cost=N%). The whole
# engine suite takes about 12 minutes per process at its own inputs, so
# 20 iterations of it (40 processes, plus 3 sensitivity comparisons) do not
# fit the calibration's 8-hour budget; this file keeps one task of each
# kind the suite measures: the commit path (commit.alg), a checkpoint
# (checkpoint.alg), the graph digest, label scan, 2-hop expansion and
# indexed lookups (cache.alg, index-build.alg).
#
# Rounds 1-2 ("Size"): synthetic graphs of 20 000 and 80 000 nodes with 4
# edges per node, so that the A/A coefficient of variation of each task can
# be read at two input sizes (minimal stable input).
# Repetitions: 23 runs of each measured task (warm.skip 3 + 20).
# Warmup: warmup.sec=0. A process lasts about 8 s and its first round
# under 4 s, so luceneutil's 5 s time warmup would drop the whole first
# round; the 3 runs warm.skip drops per task are the in-process warmup, as
# in the micro files.
#
# Checks: GraphDigest after the writes records the graph's digest per
# round; ScanLabel, Expand and LookupByIndex record their row counts.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench compare --baseline . algs/calibration/engine.alg

graph.source=synthetic
synthetic.nodes=n:20000:80000
synthetic.edges=e:80000:320000
synthetic.types=2
synthetic.skew=1.0
batch.size=1000
tx.size=100
source.forever=true
memory.cap=256M
warmup.sec=0
log.step=0
task.max.depth.log=1

{ "Size"
    ResetSystemErase
    CreateDatabase
    BulkImport
    CreateIndex(range, node, N, id)
    OpenSession
    { "Write" AddNodes } : 23
    GraphDigest
    { "Ckpt" Checkpoint } : 23
    { "Scan" ScanLabel(label=N) } : 23
    { "ExpandRep" { "Expand100" Expand(1, T0, out, sample=MATCH (n:N) RETURN n.id) > : 100 } : 23
    { "PointRep" { "Point100" LookupByIndex(label=N, key=id, sample=MATCH (n:N) RETURN n.id) > : 100 } : 23
    CloseSession
    CloseDatabase
    NewRound
} : 2

RepSumByNameRound
