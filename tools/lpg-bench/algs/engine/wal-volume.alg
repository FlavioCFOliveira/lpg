# engine/wal-volume.alg - WAL volume by kind of write (rmp #22; TS-30 Suites).
#
# Purpose: the bytes of WAL and the latency of a commit for the writes that
# TS-09 "Volume" does not cover (it measures one edge per commit), with and
# without full page images. Unverified point 2 of TS-30.
# Pattern: Lucene conf/indexing.alg (rounds of a property) @ 3d903e3,
# Apache-2.0.
#
# Rounds 1-4: tx.size 1, 10, 100, 1000. Per round, on a fresh database and
# always with one writer: "Nodes" adds every node; then the Range index on
# (:N {id}); "EdgesFirst" adds the edges after a Checkpoint; "PropsFirst" sets
# one property on every node after a Checkpoint, so each page's first change
# writes a full page image; "PropsAgain" sets it again with no Checkpoint
# between, so the pages already have their image. The automatic checkpoints
# are held off, so that none moves the redo point inside a sequence.
#
# Metrics to read, per name and round: log.appended_bytes /
# transaction.committed (bytes per commit) and log.appended_bytes / records
# (bytes per element); log.frames; transaction.commit_latency; write_bytes
# and syncs (persistent storage only).
#
# Checks: GraphDigest at the end of each round; the write tasks check the
# elements they write.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/engine/wal-volume.alg
#
# Not calibrated: this file has had no A/A run (rmp #22). Read the cv and n of
# every figure before drawing a conclusion from it.

graph.source=synthetic
synthetic.nodes=5000
synthetic.edges=5000
synthetic.types=1
synthetic.skew=0
batch.size=1000
source.forever=false
memory.cap=256M
tx.size=tx:1:10:100:1000
tuning.checkpoint_commits=1000000
tuning.checkpoint_interval=1h
tuning.checkpoint_wal_bytes=4G
report.metrics=transaction.committed,transaction.commit_latency,log.appended_bytes,log.frames,log.flushes,log.groups,log.size
log.step=0
task.max.depth.log=1

{ "Rounds"
    ResetSystemErase
    ResetInputs
    CreateDatabase
    { "Nodes" AddNodes } : *
    CreateIndex(range, node, N, id)
    Checkpoint
    { "EdgesFirst" AddEdges } : *
    ResetInputs
    Checkpoint
    { "PropsFirst" UpdateProps(prop=u, type=int) } : *
    ResetInputs
    { "PropsAgain" UpdateProps(prop=u, type=int) } : *
    GraphDigest
    CloseDatabase
    NewRound
} : 4

RepSumByNameRound
RepSumByName
