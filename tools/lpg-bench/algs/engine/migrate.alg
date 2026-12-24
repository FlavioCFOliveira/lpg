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
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/engine.alg calibrated its kinds of task.
# Calibrated kinds in this file: AddNodes, BulkImport, GraphDigest.
# Not calibrated: CheckIntegrity, EvictOsCache, Migrate.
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
