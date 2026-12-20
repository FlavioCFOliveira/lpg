# portal-base/load-parallel.alg - transactional parallel load of the Portal BASE graph (rmp #125; TS-30 Suites).
#
# Purpose: how the transactional import scales with the number of sessions K:
# TxImport(K) imports disjoint node parts on K sessions
# (ImportMode::Transactional), then creates the edges by concurrent
# serializable GQL batches, retrying a batch aborted for its concurrency
# alone (rmp #119; sprint 9's parallel path, rmp #108 DECISION 1170).
# Pattern: Lucene conf/indexing-multithreaded.alg (rounds of thread counts)
# @ 3d903e3, Apache-2.0.
#
# Data: portal-base: the 2025 files and the entities at graph.scale=dev
# (default), every file at --set graph.scale=full (rmp #211).
# Rounds 1-5: K = 1, 2, 4, 8, 16, with the property concurrency (report
# column k) equal to K, so that the diagnosis panel gives the speedup,
# efficiency and Karp-Flatt serial fraction of "ParallelLoad" over the
# rounds. Per round, on a fresh database: the key indexes first (the edge
# batches match their endpoints by key; TxImport creates none), then
# "ParallelLoad", the digest check and CheckIntegrity. Before it, on its own
# fresh database, "BulkScaling": the bulk importer (FastLoad) on N = K
# worker threads, BulkImport(threads=K), and the digest check (rmp #216,
# #217), so that the panel gives the bulk importer's speedup too.
#
# Metrics to read: elapsedSec of "ParallelLoad" by round, speedup and serial
# fraction; transaction.committed, transaction.rollbacks and
# transaction.failed_commits (concurrency aborts and retries); off-CPU share
# and voluntary context switches (lock waits); syncs and write_bytes
# (persistent storage only); space.
#
# Checks: the graph digest after loading is recorded under the same key as
# BulkImport's, so every K must give the same graph (bulk = parallel, as
# sprint 9 checks), and PortalBaseOracle(digest) compares it with the rmp
# #109 report; CheckIntegrity.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/portal-base/load-parallel.alg
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/portal-base.alg calibrated its kinds of
# task.
# Calibrated kinds in this file: BulkImport, CreateIndex.
# Not calibrated: CheckIntegrity, PortalBaseOracle, TxImport.
# Smallest input with a stable A/A cv (at most 5 % over 20 processes): a
# random-walk sample of 40 000 nodes and 215 539 edges of the dev set: the
# nine aggregations of queries.tasks cv 1.3 to 3.0 %, TwoHop 4.4 %, WCC
# 0.5 %, PageRank 0.7 %; batches of 100 indexed lookups by contract id 7.0 %
# (not stable by this rule). At 10 000 nodes WCC (1.0 %) and PageRank
# (0.8 %) are stable; the queries and lookups of that size all ended within
# warmup.sec (5 s) and have no figure. The dev set itself was not compared
# A/A (one aggregation takes 1 to 3 s there).
# Smallest repetition count: 3 kept runs give a cv within 0.5 points of the
# cv from 10 (task.repeat.count 13, warm.skip 3).

graph.source=portal-base
batch.size=1000
# TxImport's edge batches (rmp #119: batch= or tx.size): 128, the geometric middle
# of the 64..=256 range the sprint 9 dataset harness draws per seed
# (src/test_support/datasets/ldbc_snb_tests.rs:676, graphalytics_tests.rs:122).
tx.size=128
memory.cap=256M
concurrency=k:1:2:4:8:16
report.metrics=transaction.committed,transaction.rollbacks,transaction.failed_commits,transaction.commit_latency,log.flushes,log.groups,index.range.populated
log.step=0
task.max.depth.log=1

ResetSystemErase
CreateDatabase
{ "BulkScaling" BulkImport(threads=1) }
PortalBaseOracle(digest)
CloseDatabase
ResetSystemErase
CreateDatabase
{ "KeyIndexes"
    CreateIndex(range, node, Contract, idcontrato)
    CreateIndex(range, node, Entity, key)
    CreateIndex(range, node, Procedure, idprocedimento)
    CreateIndex(range, node, CPV, code)
    CreateIndex(range, node, NUTS, code)
    CreateIndex(range, node, Location, name)
    CreateIndex(range, node, Announcement, idAnuncio)
    CreateIndex(range, node, Modification, key)
}
{ "ParallelLoad" TxImport(1) }
PortalBaseOracle(digest)
CheckIntegrity
CloseDatabase
NewRound

ResetSystemErase
CreateDatabase
{ "BulkScaling" BulkImport(threads=2) }
PortalBaseOracle(digest)
CloseDatabase
ResetSystemErase
CreateDatabase
{ "KeyIndexes"
    CreateIndex(range, node, Contract, idcontrato)
    CreateIndex(range, node, Entity, key)
    CreateIndex(range, node, Procedure, idprocedimento)
    CreateIndex(range, node, CPV, code)
    CreateIndex(range, node, NUTS, code)
    CreateIndex(range, node, Location, name)
    CreateIndex(range, node, Announcement, idAnuncio)
    CreateIndex(range, node, Modification, key)
}
{ "ParallelLoad" TxImport(2) }
PortalBaseOracle(digest)
CheckIntegrity
CloseDatabase
NewRound

ResetSystemErase
CreateDatabase
{ "BulkScaling" BulkImport(threads=4) }
PortalBaseOracle(digest)
CloseDatabase
ResetSystemErase
CreateDatabase
{ "KeyIndexes"
    CreateIndex(range, node, Contract, idcontrato)
    CreateIndex(range, node, Entity, key)
    CreateIndex(range, node, Procedure, idprocedimento)
    CreateIndex(range, node, CPV, code)
    CreateIndex(range, node, NUTS, code)
    CreateIndex(range, node, Location, name)
    CreateIndex(range, node, Announcement, idAnuncio)
    CreateIndex(range, node, Modification, key)
}
{ "ParallelLoad" TxImport(4) }
PortalBaseOracle(digest)
CheckIntegrity
CloseDatabase
NewRound

ResetSystemErase
CreateDatabase
{ "BulkScaling" BulkImport(threads=8) }
PortalBaseOracle(digest)
CloseDatabase
ResetSystemErase
CreateDatabase
{ "KeyIndexes"
    CreateIndex(range, node, Contract, idcontrato)
    CreateIndex(range, node, Entity, key)
    CreateIndex(range, node, Procedure, idprocedimento)
    CreateIndex(range, node, CPV, code)
    CreateIndex(range, node, NUTS, code)
    CreateIndex(range, node, Location, name)
    CreateIndex(range, node, Announcement, idAnuncio)
    CreateIndex(range, node, Modification, key)
}
{ "ParallelLoad" TxImport(8) }
PortalBaseOracle(digest)
CheckIntegrity
CloseDatabase
NewRound

ResetSystemErase
CreateDatabase
{ "BulkScaling" BulkImport(threads=16) }
PortalBaseOracle(digest)
CloseDatabase
ResetSystemErase
CreateDatabase
{ "KeyIndexes"
    CreateIndex(range, node, Contract, idcontrato)
    CreateIndex(range, node, Entity, key)
    CreateIndex(range, node, Procedure, idprocedimento)
    CreateIndex(range, node, CPV, code)
    CreateIndex(range, node, NUTS, code)
    CreateIndex(range, node, Location, name)
    CreateIndex(range, node, Announcement, idAnuncio)
    CreateIndex(range, node, Modification, key)
}
{ "ParallelLoad" TxImport(16) }
PortalBaseOracle(digest)
CheckIntegrity
CloseDatabase

RepSumByNameRound
RepSumByName
