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
