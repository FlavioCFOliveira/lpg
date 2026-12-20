# engine/backup-restore.alg - online backup and restore (rmp #124; TS-30 Suites).
#
# Purpose: what a backup and a restore cost, cold (OS cache dropped) and warm,
# and how much they read and write: Database::backup into
# <LPG_BENCH_WORK_DIR>/backup, Database::restore into
# <LPG_BENCH_WORK_DIR>/restore (rmp #119).
# Pattern: Lucene conf/indexing.alg (load, then measured maintenance steps)
# @ 3d903e3, Apache-2.0.
#
# Rounds 1-2 by memory.cap: 16M (the pool holds a small part of the
# database) and 1G (all of it). Per round, on a fresh database holding the
# synthetic graph: "BackupCold" after EvictOsCache, "BackupWarm" after Warm,
# then Restore of the last backup, CheckIntegrity on the restored database,
# and a cold and a warm scan of it.
#
# Metrics to read: elapsedSec, read_bytes, write_bytes, Storage operations
# and syncs of Backup and Restore (persistent storage only), space after
# each task, the cache verdict of the scans after the restore.
#
# Checks: the load digest of BulkImport (equal in both rounds);
# CheckIntegrity of the restored database (a problem fails the run);
# GraphDigest before the backup and after the restore. The framework keys
# the two digests by line, so their equality is read from the results file,
# not enforced (rmp #124 hand-over).
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/engine/backup-restore.alg
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/engine.alg calibrated its kinds of task.
# Calibrated kinds in this file: BulkImport, GraphDigest.
# Not calibrated: Backup, CheckIntegrity, EvictOsCache, Restore, Warm.
# Smallest input with a stable A/A cv (at most 5 % over 20 processes):
# synthetic graphs of 20 000 nodes and 80 000 edges (the smaller of the two
# calibrated sizes, 20 000 and 80 000 nodes) for ScanLabel (cv 1.3 %),
# AddNodes with tx.size 100 (2.3 %), Checkpoint (1.3 %), GraphDigest
# (1.2 %), BulkImport (3.4 %) and 2-hop Expand in batches of 100 (3.2 %;
# 6.3 % at 80 000 nodes). Batches of 100 indexed lookups (LookupByIndex)
# stay at 5.7 % at both sizes: not stable by this rule.
# Smallest repetition count: 13 runs per measured task (warm.skip 3 + 10
# kept): the cv from 10 kept runs is within 0.9 points of the cv from 20 for
# every calibrated task; 3 kept runs suffice except for Checkpoint (5.5 % at
# 20 000 nodes).

graph.source=synthetic
synthetic.nodes=100000
synthetic.edges=400000
synthetic.types=4
synthetic.skew=1.0
batch.size=1000
memory.cap=cap:16M:1G
report.metrics=page_cache.hits,page_cache.page_faults,page_cache.evictions,store.size.database
log.step=0
task.max.depth.log=1

{ "Rounds"
    ResetSystemErase
    CreateDatabase
    BulkImport
    GraphDigest
    EvictOsCache
    { "BackupCold" Backup }
    Warm
    { "BackupWarm" Backup }
    Restore
    CheckIntegrity
    GraphDigest
    EvictOsCache
    { "ScanRestoredCold" Warm }
    { "ScanRestoredWarm" Warm }
    CloseDatabase
    NewRound
} : 2

RepSumByNameRound
RepSumByName
