# engine/backup-wal.alg - WAL kept while a backup runs (rmp #22; TS-30 Suites).
#
# Purpose: how much the WAL grows while a backup holds the recycling of its
# segments, against the same writers without a backup. Unverified point 2 of
# TS-30.
# Pattern: Lucene conf/basicNRT.alg (background writers beside the measured
# work) @ 3d903e3, Apache-2.0.
#
# Load: the synthetic graph (1 M nodes, 4 M edges), then close. Rounds 1-2:
# memory.cap at 1 % and 10 % of the database files' size. Per round, from
# cold files, 4 writers add nodes as fast as they can: "WritersAlone" for
# 10 s, then "WritersAndBackup" during one Backup. A checkpoint starts after
# 16 MiB of WAL, so segments are recycled unless the backup holds them.
#
# Metrics to read: log.appended_bytes over the interval of "Backup" (what the
# writers appended meanwhile) and the elapsedSec of "Backup"; the gauge
# log.size at the end of "Backup" against its value after "WritersAlone";
# check_point.events; the writers' rec/s with and without the backup.
#
# Checks: the load digest; CheckIntegrity after each round.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/engine/backup-wal.alg
#
# Not calibrated: this file has had no A/A run (rmp #22). Read the cv and n of
# every figure before drawing a conclusion from it.

graph.source=synthetic
synthetic.nodes=1000000
synthetic.edges=4000000
synthetic.types=4
synthetic.skew=1.0
batch.size=100
tx.size=100
source.forever=true
memory.cap=256M
tuning.checkpoint_wal_bytes=16M
report.metrics=transaction.committed,transaction.commit_latency,log.appended_bytes,log.size,log.segments_created,check_point.events,store.size.database
log.step=0
task.max.depth.log=2

ResetSystemErase
CreateDatabase
BulkImport
CloseDatabase
SetProp(memory.cap, cap:1%:10%)

{ "CapRounds"
    EvictOsCache
    OpenDatabase
    ResetInputs
    [ "WritersAlone" { AddNodes } : 10s ] : 4
    { "WritersAndBackup"
        [ "WritersDuring" { AddNodes } : * ] : 4 &
        { "Backup" Backup }
    }
    CheckIntegrity
    CloseDatabase
    NewRound
} : 2

RepSumByNameRound
RepSumByName
