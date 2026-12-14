# graphalytics/load.alg - loading an LDBC Graphalytics graph (rmp #127; TS-30 Suites).
#
# Purpose: what lpg's two load paths cost on one Graphalytics graph: the bulk
# importer (BulkImport) and the transactional parallel import with K
# sessions (TxImport(K)); then a cold and a warm full scan.
# Pattern: Lucene conf/indexing-multithreaded.alg @ 3d903e3, Apache-2.0; the
# two paths and their equality are sprint 9's (rmp #108, #111).
#
# Graph: one per run, graph.source=graphalytics:<graph>: the 14 small
# official graphs (example-directed, example-undirected, test-bfs-directed,
# test-bfs-undirected, test-cdlp-directed, test-cdlp-undirected,
# test-lcc-directed, test-lcc-undirected, test-pr-directed,
# test-pr-undirected, test-sssp-directed, test-sssp-undirected,
# test-wcc-directed, test-wcc-undirected) are the quick tier; wiki-Talk, kgs
# and dota-league run once on persistent storage: at graph.scale=dev
# (default) their BFS-closed prefixes, at --set graph.scale=full the whole
# graphs (rmp #211). Vertices are (:V {id}),
# edges [:E {weight}] (rmp #111).
# Round 1: "BulkLoad" (lpg's default worker count: the smaller of 8
# and the available threads), CheckIntegrity, "ScanCold" after EvictOsCache, "ScanWarm".
# Rounds 2-5: "BulkScaling", the bulk importer on K worker threads
# (BulkImport(threads=K), rmp #216, #217) on its own fresh database; then
# the index on V.id (TxImport's edge batches match their endpoints by id),
# then "ParallelLoad" with K = 1, 2, 4, 8 and concurrency (column k) = K.
#
# Metrics to read: elapsedSec and rec/s of "BulkLoad" and "ParallelLoad";
# speedup and serial fraction over rounds 2-5; store.spill_bytes,
# write_bytes, syncs (persistent storage only); heap peak; space; the cache
# verdict of the scans.
#
# Checks: the graph digest after loading is recorded under one key for every
# load of the graph, so bulk and every K must give the same graph (rmp #111
# digests: dota-league 3A0735F23B5D9612, kgs 718E553651ADAEC9, wiki-Talk
# 9B52DD2F79EE73A6, TEST 1568); CheckIntegrity.
#
# Run: LPG_BENCH_WORK_DIR=<dir> lpg-bench run algs/graphalytics/load.alg --set graph.source=graphalytics:<graph>

graph.source=graphalytics:example-directed
batch.size=1000
# TxImport's edge batches (rmp #119: batch= or tx.size): 128, the geometric middle
# of the 64..=256 range the sprint 9 dataset harness draws per seed
# (src/test_support/datasets/ldbc_snb_tests.rs:676, graphalytics_tests.rs:122).
tx.size=128
memory.cap=1G
concurrency=k:1:1:2:4:8
report.metrics=store.spill_bytes,store.size.database,transaction.committed,transaction.rollbacks,page_cache.page_faults,page_cache.evictions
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

ResetSystemErase
CreateDatabase
{ "BulkScaling" BulkImport(threads=1) }
CloseDatabase
ResetSystemErase
CreateDatabase
CreateIndex(range, node, V, id)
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
CreateIndex(range, node, V, id)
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
CreateIndex(range, node, V, id)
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
CreateIndex(range, node, V, id)
{ "ParallelLoad" TxImport(8) }
CheckIntegrity
CloseDatabase

RepSumByNameRound
RepSumByName
