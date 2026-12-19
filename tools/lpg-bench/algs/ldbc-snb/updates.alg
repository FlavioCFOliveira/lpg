# ldbc-snb/updates.alg - the interactive updates IU1-IU8 from the update streams (rmp #126; TS-30 Suites).
#
# Purpose: what each update type costs (inserts of persons, forums, posts,
# comments, likes, memberships and friendships, each in its transaction with
# its element statements), alone and against a cold cache, and the commit,
# WAL and fsync work behind it.
# Source: the official update streams of the dataset,
# updateStream_0_0_person.csv and updateStream_0_0_forum.csv, merged by
# scheduled start time and decoded as driver v1.2.0 decodes them
# (WriteEventStreamReaderRegex); each event runs the rmp #110 translation of
# its type (snb.tasks, categories IU1-IU8 and the element statements), as
# rmp #110's replay runs an update. All eight types are translated.
# Pattern: Lucene conf/indexing.alg (measured writes, then a check) @
# 3d903e3, Apache-2.0.
#
# Data: snb: SF0.1 at graph.scale=dev (default), SF1 at --set graph.scale=full
# (rmp #211).
# Load: BulkImport, the R-LDBCI indexes (the updates match their endpoints by
# id). "UpdatesCold" after EvictOsCache: the first 2 000 events of the merged
# streams; "UpdatesWarm": the next 8 000 (10 000 events hold every type at
# SF0.1: 7 IU1, 1 225 IU2, 920 IU3, 122 IU4, 2 931 IU5, 1 434 IU6, 3 228 IU7,
# 133 IU8, counted 2026-12-13). ": *" in place of a count applies the whole
# streams (287 330 events at SF0.1). Then the counts of counts.tasks, the
# graph digest and CheckIntegrity.
#
# Metrics to read: per update type (labels on SnbUpdate) the median, rec/s and
# the latency histogram of SnbUpdate; transaction.committed,
# transaction.commit_latency, log.flushes, log.groups, log.appended_bytes;
# syncs and write_bytes (persistent storage only); page_cache.flushes and
# evictions; heap per update; space growth.
#
# Checks: every update checks its write counters (the nodes and edges its
# type creates; an element statement creates one edge per row it returns): a
# MATCH that finds no endpoint fails the run; the counts and the digest
# after the updates must be equal across competitors; CheckIntegrity.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/ldbc-snb/updates.alg
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/ldbc-snb.alg calibrated its kinds of
# task.
# Calibrated kinds in this file: CreateIndex.
# Not calibrated: CheckIntegrity, EvictOsCache, SnbUpdate.
# Smallest input with a stable A/A cv (at most 5 % over 20 processes):
# SF0.1, the smallest official scale (a smaller sample would break the
# official parameters of the operations, so no smaller input was
# calibrated): IS2, IC2, IC8, IC11, IC13 cv 0.7 to 4.3 % per operation, the
# index builds 1.9 to 3.8 %; IS3 3.7 to 10.0 %; IS1, IS4, IS5, IS6 and IS7
# (runs of 50 to 90 microseconds) 7.9 to 12.9 %, not stable by this rule.
# The load ended within warmup.sec in the calibration file and has no A/A
# figure.
# Smallest repetition count: 13 runs per operation (warm.skip 3 + 10 kept):
# IC8 needs all 10 kept runs (8.0 to 9.4 % from 3 or 5); for the other
# operations 3 kept runs change the cv by at most 1.5 points.

graph.source=snb
batch.size=1000
memory.cap=256M
snb.tasks.file=snb.tasks
tasks.file=counts.tasks
task.repeat.count=1
report.metrics=transaction.committed,transaction.commit_latency,log.flushes,log.groups,log.appended_bytes,page_cache.flushes,page_cache.evictions,page_cache.page_faults
log.step=1000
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
    CreateIndex(range, node, Message, creationDate)
    CreateIndex(range, node, Person, firstName)
    CreateIndex(range, node, Post, creationDate)
    CreateIndex(range, node, Tag, name)
    CreateIndex(range, node, TagClass, name)
}

EvictOsCache
{ "UpdatesCold" SnbUpdate } : 2000
{ "UpdatesWarm" SnbUpdate } : 8000

{ "Counts" QueryAll } : 8
GraphDigest
CheckIntegrity
CloseDatabase

RepSumByName
