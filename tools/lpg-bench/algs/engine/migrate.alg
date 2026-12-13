# engine/migrate.alg - on-disk format migration (rmp #124; TS-30 Suites).
#
# Purpose: what Database::migrate costs on a closed database of the synthetic
# graph (rmp #119): the pages it reads and rewrites, its fsyncs, its time.
# The databases this file builds are of the current format, so Migrate takes
# its no-change path and records migrated = 0; the step from the test-only
# format 0 is measured by the micro layer (lpg src/ops/migrate/format0.rs,
# feature bench, rmp #122), since no task writes a format-0 database.
# Pattern: Lucene conf/indexing.alg (load, then a measured step) @ 3d903e3,
# Apache-2.0.
#
# Rounds 1-2 by size: the graph of BulkImport, then the same graph after
# AddNodes of 64 more batches (a larger database, more pages to read).
# Per round: "MigrateCold" after EvictOsCache, a reopen, CheckIntegrity.
#
# Metrics to read: elapsedSec, read_bytes, write_bytes, Storage operations
# and syncs of Migrate (persistent storage only), the extra figure migrated,
# space before and after.
#
# Checks: the load digest of BulkImport; CheckIntegrity after each migration
# (a problem fails the run); GraphDigest after each reopen.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/engine/migrate.alg

graph.source=synthetic
synthetic.nodes=100000
synthetic.edges=400000
synthetic.types=4
synthetic.skew=1.0
batch.size=1000
tx.size=1000
memory.cap=64M
log.step=0
task.max.depth.log=1

ResetSystemErase
CreateDatabase
BulkImport
EvictOsCache
{ "MigrateCold" Migrate }
OpenDatabase
CheckIntegrity
GraphDigest
NewRound

{ "Grow" AddNodes } : 64
EvictOsCache
{ "MigrateCold" Migrate }
OpenDatabase
CheckIntegrity
GraphDigest
CloseDatabase

RepSumByNameRound
RepSumByName
