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
