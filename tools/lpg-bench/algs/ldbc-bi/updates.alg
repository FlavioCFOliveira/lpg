# ldbc-bi/updates.alg - the daily batches of LDBC SNB BI (rmp #515; TS-30 Suites).
#
# Purpose: what one day of inserts and deletes costs on SF1, with the
# precomputation it makes stale, and what the queries cost afterwards.
# Pattern: a power batch of the reference (neo4j/benchmark.py): the writes,
# the precomputation, then every query.
#
# Source of the queries: ldbc/ldbc_snb_bi @ 47dd38b, Apache-2.0, Copyright
# [2020-]2026 Linked Data Benchmark Council; the changes to each are in
# src/suites/ldbc_bi/bi-<n>.gql. BI15 is absent: lpg's GQL cannot express it.
# BI19 and BI20 use precomputed paths, as the reference does.
#
# Data: LDBC SNB BI SF1 (snb-bi:monster), prepared by the test
# ldbc_bi_sf1_matches_the_reference_on_neo4j. Persistent storage only.
# Batches: 2012-11-29, 2012-11-30 and 2012-12-01, the first three of the
# reference. Each: BiDropPrecomputed, BiBatch (inserted nodes, inserted edges,
# deleted nodes, deleted edges; one transaction per statement of at most 1000
# rows), BiPrecompute. The reference's write time is the sum of the three.
# Then "ReadsAfter": every variant once per selected parameter row.
#
# Metrics to read: elapsedSec and rec/s of BiBatch; unmatched_rows (edge rows
# without an endpoint, which the reference skips too); the times of the two
# precomputation tasks; commit latency; log bytes; evictions.
#
# Checks: every inserted node row creates one node; no auxiliary node is left
# after BiDropPrecomputed; the graph digest and the results after the batches
# are equal on every run; CheckIntegrity.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/ldbc-bi/updates.alg
#
# Calibration: not calibrated. memory.cap, tasks.per.category and
# task.repeat.count are first values, chosen before any run (rmp #515).

graph.source=snb-bi:monster
batch.size=1000
memory.cap=1G
bi.tasks.file=bi.tasks
bi.precompute.file=precompute.tasks
bi.updates.file=updates.tasks
tasks.per.category=3
task.repeat.count=1
report.metrics=transaction.committed,transaction.commit_latency,log.appended_bytes,page_cache.hits,page_cache.page_faults,page_cache.evictions,db.query.execution.latency.millis,store.spill_bytes
log.step=0
task.max.depth.log=1

ResetSystemErase
CreateDatabase
BulkImport
{ "Indexes"
    CreateIndex(range, node, City, id)
    CreateIndex(range, node, Comment, id)
    CreateIndex(range, node, Country, id)
    CreateIndex(range, node, Forum, id)
    CreateIndex(range, node, Message, id)
    CreateIndex(range, node, Organisation, id)
    CreateIndex(range, node, Person, id)
    CreateIndex(range, node, Post, id)
    CreateIndex(range, node, Tag, id)
    CreateIndex(range, node, Country, name)
    CreateIndex(range, node, Tag, name)
    CreateIndex(range, node, TagClass, name)
    CreateIndex(range, node, Person, firstName)
    CreateIndex(range, node, Message, creationDate)
    CreateIndex(range, node, Post, creationDate)
    CreateIndex(range, node, Forum, creationDate)
    CreateIndex(range, edge, KNOWS, creationDate)
}
BiPrecompute

{ "Batch" BiDropPrecomputed BiBatch(2012-11-29) BiPrecompute } : 1
{ "Batch" BiDropPrecomputed BiBatch(2012-11-30) BiPrecompute } : 1
{ "Batch" BiDropPrecomputed BiBatch(2012-12-01) BiPrecompute } : 1
{ "ReadsAfter"
    { BiOp(1) } : 3
    { BiOp(2a) } : 3
    { BiOp(2b) } : 3
    { BiOp(3) } : 3
    { BiOp(4) } : 3
    { BiOp(5) } : 3
    { BiOp(6) } : 3
    { BiOp(7) } : 3
    { BiOp(8a) } : 3
    { BiOp(8b) } : 3
    { BiOp(9) } : 3
    { BiOp(10a) } : 3
    { BiOp(10b) } : 3
    { BiOp(11) } : 3
    { BiOp(12) } : 3
    { BiOp(13) } : 3
    { BiOp(14a) } : 3
    { BiOp(14b) } : 3
    { BiOp(16a) } : 3
    { BiOp(16b) } : 3
    { BiOp(17) } : 3
    { BiOp(18) } : 3
    { BiOp(19a) } : 3
    { BiOp(19b) } : 3
    { BiOp(20a) } : 3
    { BiOp(20b) } : 3
}

GraphDigest
CheckIntegrity
CloseDatabase

RepSumByName
