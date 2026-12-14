# engine/checkpoint.alg - checkpoints under a write load (rmp #124; TS-30 Suites).
#
# Purpose: what a checkpoint costs and how often the write load triggers one:
# pages written, bytes flushed, segments recycled, and the effect on commit
# throughput, by checkpoint trigger (tuning.checkpoint_commits by round). The
# final checkpoint of a close is measured as its own task ("CloseCheckpoint").
# Pattern: Lucene conf/indexing-flush-by-RAM.alg (a flush trigger by round)
# @ 3d903e3, Apache-2.0.
#
# Rounds 1-3: tuning.checkpoint_commits 100, 1000, 10000 (tuning.* needs
# lpg's bench feature, TS-30 Properties). Per round, on a fresh database:
# "Writes" (64 batches of 1000 nodes in transactions of 10: 6400 commits),
# then Checkpoint, then "CloseCheckpoint" (close: final checkpoint), then a
# reopen, CheckIntegrity and Warm.
#
# Checkpoint: a checkpoint requested now through lpg's bench feature
# (lpg::bench::checkpoint, rmp #119 DECISION 1617), measured until it is
# durable (data synced, CONTROL slot written). The file also measures the
# checkpoints the engine starts itself (check_point.events) and the
# close's ("CloseCheckpoint").
#
# Metrics to read: check_point.events, check_point.duration,
# check_point.pages_written, check_point.flushed_bytes,
# check_point.segments_recycled, check_point.segments_removed, log.size, the
# rec/s of "Writes" by round, syncs and write_bytes (persistent storage
# only), space after each task.
#
# Checks: CheckIntegrity after the reopen (a problem fails the run);
# GraphDigest after the reopen.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/engine/checkpoint.alg

graph.source=synthetic
synthetic.nodes=64000
synthetic.edges=0
synthetic.types=1
synthetic.skew=0
batch.size=1000
tx.size=10
source.forever=true
memory.cap=64M
tuning.checkpoint_commits=ckpt:100:1000:10000
tuning.checkpoint_interval=1h
report.metrics=check_point.events,check_point.duration,check_point.pages_written,check_point.flushed_bytes,check_point.segments_recycled,check_point.segments_removed,log.size,log.flushes,transaction.committed,page_cache.flushes
log.step=0
task.max.depth.log=1

{ "Rounds"
    ResetSystemErase
    CreateDatabase
    { "Writes" AddNodes } : 64
    Checkpoint
    { "CloseCheckpoint" CloseDatabase }
    OpenDatabase
    CheckIntegrity
    GraphDigest
    Warm
    CloseDatabase
    NewRound
} : 3

RepSumByNameRound
RepSumByName
