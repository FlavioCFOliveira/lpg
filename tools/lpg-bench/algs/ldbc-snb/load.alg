# ldbc-snb/load.alg - loading the LDBC SNB Interactive graph (rmp #126; TS-30 Suites).
#
# Purpose: what lpg's two load paths cost on the social network: the bulk
# importer (BulkImport, ImportMode::FastLoad, one request) and the
# transactional parallel import with K sessions (TxImport(K)), with time,
# CPU, heap, spill, fsyncs, bytes written and space; then a cold and a warm
# full scan.
# Pattern: Lucene conf/indexing-multithreaded.alg (rounds of thread counts)
# @ 3d903e3, Apache-2.0; the two paths are sprint 9's (rmp #108, #110).
#
# Data: graph.source=snb is SF0.1 at graph.scale=dev (default) and SF1 at
# --set graph.scale=full (persistent storage; rmp #211). Dataset, data
# model (KNOWS in both directions) and conversion: sprint 9 rmp #110.
# Round 1: "BulkLoad" (lpg's default worker count: the smaller of 8
# and the available threads), CheckIntegrity, "ScanCold" after EvictOsCache, "ScanWarm".
# Rounds 2-5: "BulkScaling", the bulk importer on K worker threads
# (BulkImport(threads=K), rmp #216, #217) on its own fresh database; then
# the key indexes (TxImport's edge batches match
# their endpoints by id; it creates none), then "ParallelLoad" with
# K = 1, 2, 4, 8 and the property concurrency (column k) equal to K, so
# that the diagnosis panel gives speedup and serial fraction over rounds
# 2-5; then CheckIntegrity.
#
# Metrics to read: elapsedSec and rec/s of "BulkLoad" and "ParallelLoad";
# store.spill_bytes, write_bytes, syncs (persistent storage only); heap
# peak; transaction.rollbacks (concurrency aborts retried); off-CPU share;
# space after each load; the cache verdict of the scans.
#
# Checks: the graph digest after loading is recorded under one key for every
# load of this source, so the bulk load and every K must give the same graph
# (rmp #110 checks the same equality; its digest of SF0.1 is 1B37E9CF894C929C,
# of SF1 B6372F1C69A40DB0, TEST 1502 and 1563); CheckIntegrity.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/ldbc-snb/load.alg

graph.source=snb
batch.size=1000
# TxImport's edge batches (rmp #119: batch= or tx.size): 128, the geometric middle
# of the 64..=256 range the sprint 9 dataset harness draws per seed
# (src/test_support/datasets/ldbc_snb_tests.rs:676, graphalytics_tests.rs:122).
tx.size=128
memory.cap=256M
concurrency=k:1:1:2:4:8
report.metrics=store.spill_bytes,store.size.database,transaction.committed,transaction.rollbacks,log.appended_bytes,page_cache.page_faults,page_cache.evictions
log.step=0
task.max.depth.log=1

ResetSystemErase
CreateDatabase
{ "BulkLoad" BulkImport }
CheckIntegrity
EvictOsCache
{ "ScanCold" Warm }
{ "ScanWarm" Warm }
CloseDatabase
NewRound

{ "Parallel"
    ResetSystemErase
    CreateDatabase
    { "BulkScaling" BulkImport(threads=1) }
    CloseDatabase
    ResetSystemErase
    CreateDatabase
    { "KeyIndexes"
        CreateIndex(range, node, Place, id)
        CreateIndex(range, node, Organisation, id)
        CreateIndex(range, node, TagClass, id)
        CreateIndex(range, node, Tag, id)
        CreateIndex(range, node, Forum, id)
        CreateIndex(range, node, Person, id)
        CreateIndex(range, node, Comment, id)
        CreateIndex(range, node, Post, id)
    }
    { "ParallelLoad" TxImport(1) }
    CheckIntegrity
    CloseDatabase
    NewRound

    ResetSystemErase
    CreateDatabase
    { "BulkScaling" BulkImport(threads=2) }
    CloseDatabase
    ResetSystemErase
    CreateDatabase
    { "KeyIndexes"
        CreateIndex(range, node, Place, id)
        CreateIndex(range, node, Organisation, id)
        CreateIndex(range, node, TagClass, id)
        CreateIndex(range, node, Tag, id)
        CreateIndex(range, node, Forum, id)
        CreateIndex(range, node, Person, id)
        CreateIndex(range, node, Comment, id)
        CreateIndex(range, node, Post, id)
    }
    { "ParallelLoad" TxImport(2) }
    CheckIntegrity
    CloseDatabase
    NewRound

    ResetSystemErase
    CreateDatabase
    { "BulkScaling" BulkImport(threads=4) }
    CloseDatabase
    ResetSystemErase
    CreateDatabase
    { "KeyIndexes"
        CreateIndex(range, node, Place, id)
        CreateIndex(range, node, Organisation, id)
        CreateIndex(range, node, TagClass, id)
        CreateIndex(range, node, Tag, id)
        CreateIndex(range, node, Forum, id)
        CreateIndex(range, node, Person, id)
        CreateIndex(range, node, Comment, id)
        CreateIndex(range, node, Post, id)
    }
    { "ParallelLoad" TxImport(4) }
    CheckIntegrity
    CloseDatabase
    NewRound

    ResetSystemErase
    CreateDatabase
    { "BulkScaling" BulkImport(threads=8) }
    CloseDatabase
    ResetSystemErase
    CreateDatabase
    { "KeyIndexes"
        CreateIndex(range, node, Place, id)
        CreateIndex(range, node, Organisation, id)
        CreateIndex(range, node, TagClass, id)
        CreateIndex(range, node, Tag, id)
        CreateIndex(range, node, Forum, id)
        CreateIndex(range, node, Person, id)
        CreateIndex(range, node, Comment, id)
        CreateIndex(range, node, Post, id)
    }
    { "ParallelLoad" TxImport(8) }
    CheckIntegrity
    CloseDatabase
}

RepSumByNameRound
RepSumByName
