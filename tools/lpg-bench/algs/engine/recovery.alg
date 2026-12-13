# engine/recovery.alg - crash recovery (rmp #124; TS-30 Suites).
#
# Purpose: how long an open takes after a crash, and what it replays, by the
# number of committed transactions not yet checkpointed. Recover(N) kills a
# writer process (SIGKILL) after N committed transactions, then measures the
# open, which replays them from the WAL (TS-13; rmp #119).
# Pattern: Lucene's crash tests have no benchmark counterpart; the shape is
# Lucene conf/indexing.alg (load, then a measured maintenance step per round)
# @ 3d903e3, Apache-2.0.
#
# Rounds 1-3: Recover(100), Recover(1000), Recover(10000), each on a fresh
# database holding the synthetic graph (BulkImport). Checkpoints are held off
# (tuning.checkpoint_commits, tuning.checkpoint_interval,
# tuning.checkpoint_wal_bytes above the writes of a round) so that the open
# replays all N commits.
#
# Metrics to read: elapsedSec of Recover(N) by round (open time), read_bytes
# and Storage reads of the WAL (persistent storage only), log.frames, CPU per
# record, space; the growth of the open time with N (rounds).
#
# Checks: CheckIntegrity after each recovery (a problem fails the run);
# GraphDigest after each recovery (competitors must agree per round); the
# load digest of BulkImport.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/engine/recovery.alg

graph.source=synthetic
synthetic.nodes=100000
synthetic.edges=400000
synthetic.types=4
synthetic.skew=1.0
batch.size=1000
memory.cap=64M
tuning.checkpoint_commits=1000000
tuning.checkpoint_interval=1h
tuning.checkpoint_wal_bytes=4G
report.metrics=log.frames,log.appended_bytes,check_point.events,page_cache.page_faults,page_cache.hits
log.step=0
task.max.depth.log=1

ResetSystemErase
CreateDatabase
BulkImport
Recover(100)
CheckIntegrity
GraphDigest
CloseDatabase
NewRound

ResetSystemErase
CreateDatabase
BulkImport
Recover(1000)
CheckIntegrity
GraphDigest
CloseDatabase
NewRound

ResetSystemErase
CreateDatabase
BulkImport
Recover(10000)
CheckIntegrity
GraphDigest
CloseDatabase

RepSumByNameRound
RepSumByName
