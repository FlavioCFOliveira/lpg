# engine/commit.alg - the commit path (rmp #124; TS-30 Suites).
#
# Purpose: what one commit costs, by transaction size and by number of
# concurrent writers: group commit, log flushes, fsyncs and CPU per element.
# Pattern: Lucene conf/indexing.alg and indexing-multithreaded.alg
# (rounds of a property, [ ] : K writer threads) @ 3d903e3, Apache-2.0.
#
# Source: the synthetic graph, nodes only (synthetic.nodes is the work of
# one round: 64 batches of batch.size nodes). Durability: lpg has no mode
# that turns fsync off, so no durability setting exists (TS-30 Properties).
#
# Rounds 1-4 ("TxSize"): tx.size 1, 10, 100, 1000; per round, on a fresh
#   database, "OneWriter" (one thread, 64 batches) and "FourWriters"
#   (4 threads x 16 batches, the same 64 batches).
# Rounds 5-8 ("Scale"): tx.size 100 and concurrency 1, 2, 4, 8: "Writers"
#   with K threads x 64/K batches, so the total work is fixed and the
#   Karp-Flatt serial fraction is meaningful (TS-30 Hot spot attribution).
#
# Metrics to read: rec/s and elapsedSec per name and round; the metric
# deltas transaction.committed (commits; commits/s = delta / elapsedSec),
# log.flushes and log.groups (flushes per commit = log.flushes /
# transaction.committed; group size = transaction.committed / log.groups),
# log.append_batch_size, transaction.commit_latency, log.appended_bytes;
# syncs and write_bytes (persistent storage only: a tmpfs run marks them
# "tmpfs: not representative"); CPU and heap per record; the diagnosis
# panel's speedup, efficiency and serial fraction of "Writers".
#
# Checks: GraphDigest after each round records the graph's digest; every
# round writes the same 64 batches, so competitors must agree per round.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/engine/commit.alg
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/engine.alg calibrated its kinds of task.
# Calibrated kinds in this file: AddNodes, GraphDigest.
# Not calibrated: none.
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
synthetic.nodes=64000
synthetic.edges=0
synthetic.types=1
synthetic.skew=0
batch.size=1000
source.forever=true
memory.cap=256M
tx.size=tx:1:10:100:1000:100:100:100:100
concurrency=conc:1:1:1:1:1:2:4:8
report.metrics=transaction.committed,transaction.commit_latency,log.flushes,log.groups,log.append_batch_size,log.appended_bytes,page_cache.flushes
log.step=0
task.max.depth.log=1

{ "TxSize"
    ResetSystemErase
    CreateDatabase
    { "OneWriter" AddNodes } : 64
    GraphDigest
    ResetSystemErase
    CreateDatabase
    [ "FourWriters" { AddNodes } : 16 ] : 4
    GraphDigest
    CloseDatabase
    NewRound
} : 4

{ "Scale"
    ResetSystemErase
    CreateDatabase
    [ "Writers" { AddNodes } : 64 ] : 1
    GraphDigest
    CloseDatabase
    NewRound

    ResetSystemErase
    CreateDatabase
    [ "Writers" { AddNodes } : 32 ] : 2
    GraphDigest
    CloseDatabase
    NewRound

    ResetSystemErase
    CreateDatabase
    [ "Writers" { AddNodes } : 16 ] : 4
    GraphDigest
    CloseDatabase
    NewRound

    ResetSystemErase
    CreateDatabase
    [ "Writers" { AddNodes } : 8 ] : 8
    GraphDigest
    CloseDatabase
    NewRound
}

RepSumByNameRound
RepSumByName
