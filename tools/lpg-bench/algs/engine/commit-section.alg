# engine/commit-section.alg - the serial commit section with validation (rmp #22; TS-30 Suites).
#
# Purpose: the throughput that the serial section of a commit allows when the
# transactions have a read set to validate and existing pages to copy (TS-16
# steps 1 to 6). commit.alg measures INSERT only, which reads nothing.
# Unverified point 3 of TS-30.
# Pattern: Lucene conf/indexing-multithreaded.alg ([ ] : K writer threads)
# @ 3d903e3, Apache-2.0.
#
# Work of every round: 64 batches of 100 nodes, each node matched by its
# indexed id and given one property, serializable (lpg's default). Every
# round starts from the same loaded graph and no two batches share a node.
# Rounds 1-5: tx.size 1 and 1, 2, 4, 8, 16 writers. Rounds 6-10: tx.size 10
# and the same writers. The total work of a series is fixed, so its
# Karp-Flatt serial fraction is meaningful.
#
# Metrics to read: transaction.committed / elapsedSec of "Updaters";
# speedup, efficiency and serial fraction in the diagnosis panel;
# log.groups (commits per group); page_cache.flushes; the figure "retries"
# (concurrency aborts run again) and transaction.rollbacks: aborted work must
# not be read as commit cost. Group commit shares the sync between writers,
# so the time of the serial section itself comes from a second run with
# `--profile cpu`, never from the elapsed time alone.
#
# Checks: GraphDigest after each round; the property values depend on the
# round, so the digests of two rounds differ and competitors agree per round.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/engine/commit-section.alg
#
# Not calibrated: this file has had no A/A run (rmp #22). Read the cv and n of
# every figure before drawing a conclusion from it.

graph.source=synthetic
synthetic.nodes=6400
synthetic.edges=0
synthetic.types=1
synthetic.skew=0
batch.size=100
source.forever=true
memory.cap=256M
tx.size=tx:1:1:1:1:1:10:10:10:10:10
concurrency=conc:1:2:4:8:16:1:2:4:8:16
report.metrics=transaction.committed,transaction.rollbacks,transaction.failed_commits,transaction.commit_latency,log.flushes,log.groups,log.append_batch_size,log.appended_bytes,page_cache.flushes
log.step=0
task.max.depth.log=1

{ "Scale"
    ResetSystemErase
    ResetInputs
    CreateDatabase
    BulkImport
    CreateIndex(range, node, N, id)
    [ "Updaters" { UpdateProps(prop=u, type=int) } : 64 ] : 1
    GraphDigest
    CloseDatabase
    NewRound

    ResetSystemErase
    ResetInputs
    CreateDatabase
    BulkImport
    CreateIndex(range, node, N, id)
    [ "Updaters" { UpdateProps(prop=u, type=int) } : 32 ] : 2
    GraphDigest
    CloseDatabase
    NewRound

    ResetSystemErase
    ResetInputs
    CreateDatabase
    BulkImport
    CreateIndex(range, node, N, id)
    [ "Updaters" { UpdateProps(prop=u, type=int) } : 16 ] : 4
    GraphDigest
    CloseDatabase
    NewRound

    ResetSystemErase
    ResetInputs
    CreateDatabase
    BulkImport
    CreateIndex(range, node, N, id)
    [ "Updaters" { UpdateProps(prop=u, type=int) } : 8 ] : 8
    GraphDigest
    CloseDatabase
    NewRound

    ResetSystemErase
    ResetInputs
    CreateDatabase
    BulkImport
    CreateIndex(range, node, N, id)
    [ "Updaters" { UpdateProps(prop=u, type=int) } : 4 ] : 16
    GraphDigest
    CloseDatabase
    NewRound

    ResetSystemErase
    ResetInputs
    CreateDatabase
    BulkImport
    CreateIndex(range, node, N, id)
    [ "Updaters" { UpdateProps(prop=u, type=int) } : 64 ] : 1
    GraphDigest
    CloseDatabase
    NewRound

    ResetSystemErase
    ResetInputs
    CreateDatabase
    BulkImport
    CreateIndex(range, node, N, id)
    [ "Updaters" { UpdateProps(prop=u, type=int) } : 32 ] : 2
    GraphDigest
    CloseDatabase
    NewRound

    ResetSystemErase
    ResetInputs
    CreateDatabase
    BulkImport
    CreateIndex(range, node, N, id)
    [ "Updaters" { UpdateProps(prop=u, type=int) } : 16 ] : 4
    GraphDigest
    CloseDatabase
    NewRound

    ResetSystemErase
    ResetInputs
    CreateDatabase
    BulkImport
    CreateIndex(range, node, N, id)
    [ "Updaters" { UpdateProps(prop=u, type=int) } : 8 ] : 8
    GraphDigest
    CloseDatabase
    NewRound

    ResetSystemErase
    ResetInputs
    CreateDatabase
    BulkImport
    CreateIndex(range, node, N, id)
    [ "Updaters" { UpdateProps(prop=u, type=int) } : 4 ] : 16
    GraphDigest
    CloseDatabase
    NewRound
}

RepSumByNameRound
RepSumByName
