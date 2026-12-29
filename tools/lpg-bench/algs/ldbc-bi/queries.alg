# ldbc-bi/queries.alg - the LDBC SNB Business Intelligence queries (rmp #515; TS-30 Suites).
#
# Purpose: what each analytical query costs on SF1, cold and warm, its plan
# time, and how throughput scales with concurrent readers.
# Pattern: algs/ldbc-snb/complex.alg.
#
# Source of the queries: ldbc/ldbc_snb_bi @ 47dd38b, Apache-2.0, Copyright
# [2020-]2026 Linked Data Benchmark Council; the changes to each are in
# src/suites/ldbc_bi/bi-<n>.gql. BI15 stores and deletes edges in its statement,
# so it runs alone and not in the concurrent rounds.
# BI19 and BI20 use precomputed weighted edges, as the reference does.
#
# Data: LDBC SNB BI SF1 (snb-bi:monster), prepared by the test
# ldbc_bi_sf1_matches_the_reference_on_neo4j. Persistent storage only.
# Parameters: per variant, tasks.per.category of the first 30 rows of the
# official parameter file (static seed), each repeated task.repeat.count times.
# Load: BulkImport, the indexes, BiPrecompute.
# Round 1: "ColdPass" after EvictOsCache (each selected row once), Warm,
# "WarmPass" (each twice), "ExplainPass" (plan only). Rounds 2-4: "Readers",
# K threads x 4/K runs of the first variant of each query, K = 1, 2, 4;
# concurrency (column k) = K.
#
# Metrics to read: per BiOp(variant) the latency histogram and the median;
# empty_results (1 for a result without a row: a query with only such results
# measures nothing of interest); BiPrecompute's time; page_cache hits and
# misses; spill bytes; heap per query; speedup of "Readers".
#
# Checks: every result has a checksum keyed by variant, parameter row and data
# version, equal on every run, thread and round. Correctness is proven by the
# suite src/suites/ldbc_bi/, not here.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/ldbc-bi/queries.alg
#
# Calibration: not calibrated. memory.cap, tasks.per.category and
# task.repeat.count are first values, chosen before any run (rmp #515).

graph.source=snb-bi:monster
batch.size=1000
memory.cap=1G
bi.tasks.file=bi.tasks
bi.precompute.file=precompute.tasks
tasks.per.category=3
task.repeat.count=2
concurrency=k:1:1:2:4
report.metrics=page_cache.hits,page_cache.page_faults,page_cache.evictions,db.query.execution.latency.millis,store.spill_bytes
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

EvictOsCache
{ "ColdPass"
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
    { BiOp(15a) } : 3
    { BiOp(15b) } : 3
    { BiOp(16a) } : 3
    { BiOp(16b) } : 3
    { BiOp(17) } : 3
    { BiOp(18) } : 3
    { BiOp(19a) } : 3
    { BiOp(19b) } : 3
    { BiOp(20a) } : 3
    { BiOp(20b) } : 3
}
Warm
{ "WarmPass"
    { BiOp(1) } : 6
    { BiOp(2a) } : 6
    { BiOp(2b) } : 6
    { BiOp(3) } : 6
    { BiOp(4) } : 6
    { BiOp(5) } : 6
    { BiOp(6) } : 6
    { BiOp(7) } : 6
    { BiOp(8a) } : 6
    { BiOp(8b) } : 6
    { BiOp(9) } : 6
    { BiOp(10a) } : 6
    { BiOp(10b) } : 6
    { BiOp(11) } : 6
    { BiOp(12) } : 6
    { BiOp(13) } : 6
    { BiOp(14a) } : 6
    { BiOp(14b) } : 6
    { BiOp(15a) } : 6
    { BiOp(15b) } : 6
    { BiOp(16a) } : 6
    { BiOp(16b) } : 6
    { BiOp(17) } : 6
    { BiOp(18) } : 6
    { BiOp(19a) } : 6
    { BiOp(19b) } : 6
    { BiOp(20a) } : 6
    { BiOp(20b) } : 6
}
{ "ExplainPass"
    { BiOp(1, explain) } : 3
    { BiOp(2a, explain) } : 3
    { BiOp(2b, explain) } : 3
    { BiOp(3, explain) } : 3
    { BiOp(4, explain) } : 3
    { BiOp(5, explain) } : 3
    { BiOp(6, explain) } : 3
    { BiOp(7, explain) } : 3
    { BiOp(8a, explain) } : 3
    { BiOp(8b, explain) } : 3
    { BiOp(9, explain) } : 3
    { BiOp(10a, explain) } : 3
    { BiOp(10b, explain) } : 3
    { BiOp(11, explain) } : 3
    { BiOp(12, explain) } : 3
    { BiOp(13, explain) } : 3
    { BiOp(14a, explain) } : 3
    { BiOp(14b, explain) } : 3
    { BiOp(15a, explain) } : 3
    { BiOp(15b, explain) } : 3
    { BiOp(16a, explain) } : 3
    { BiOp(16b, explain) } : 3
    { BiOp(17, explain) } : 3
    { BiOp(18, explain) } : 3
    { BiOp(19a, explain) } : 3
    { BiOp(19b, explain) } : 3
    { BiOp(20a, explain) } : 3
    { BiOp(20b, explain) } : 3
}
NewRound
[ "Readers" { BiOp(1) BiOp(2a) BiOp(3) BiOp(4) BiOp(5) BiOp(6) BiOp(7) BiOp(8a) BiOp(9) BiOp(10a) BiOp(11) BiOp(12) BiOp(13) BiOp(14a) BiOp(16a) BiOp(17) BiOp(18) BiOp(19a) BiOp(20a) } : 4 ] : 1
NewRound
[ "Readers" { BiOp(1) BiOp(2a) BiOp(3) BiOp(4) BiOp(5) BiOp(6) BiOp(7) BiOp(8a) BiOp(9) BiOp(10a) BiOp(11) BiOp(12) BiOp(13) BiOp(14a) BiOp(16a) BiOp(17) BiOp(18) BiOp(19a) BiOp(20a) } : 2 ] : 2
NewRound
[ "Readers" { BiOp(1) BiOp(2a) BiOp(3) BiOp(4) BiOp(5) BiOp(6) BiOp(7) BiOp(8a) BiOp(9) BiOp(10a) BiOp(11) BiOp(12) BiOp(13) BiOp(14a) BiOp(16a) BiOp(17) BiOp(18) BiOp(19a) BiOp(20a) } : 1 ] : 4

CloseDatabase
RepSumByNameRound
RepSumByName
