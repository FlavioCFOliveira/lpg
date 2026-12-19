# ldbc-snb/interactive-mix.alg - reads in parallel with the update stream (rmp #126; TS-30 Suites).
#
# Purpose: what the update stream costs the readers and the readers cost the
# updates: per operation type latency distributions of the reads with and
# without concurrent updates, the updates' kept rate, commit and lock waits.
# The official LDBC driver and audited runs are out of scope (rmp #126); this
# is the framework's own mix, not an LDBC result.
# Pattern: Lucene conf/basicNRT.alg (writes at a rate while searching) @
# 3d903e3 and luceneutil nrtPerf.py @ 0617f58, Apache-2.0; the operations are
# rmp #110's translations.
#
# Data: snb: SF0.1 at graph.scale=dev (default), SF1 at --set graph.scale=full
# (rmp #211).
# Load: BulkImport and the R-LDBCI indexes.
# "QuietMix" (60 s): "ShortReaders", 4 threads looping IS1-IS7, and
#   "ComplexReaders", 2 threads looping IC1-IC14, alone.
# "UpdateMix" (60 s): the same readers while "Updates" applies the merged
#   update streams in order at 20 events per second in the background. The
#   framework paces by an average rate (TS-30 grammar: R/sec), not by each
#   event's scheduled start; 20/s compresses the stream's own pace (287 330
#   events over 181 days at SF0.1), as LDBC's time compression ratio does.
# No validation replay runs here: the validation file's updates are events
# of the same streams, and applying them twice would duplicate persons
# (short.alg, complex.alg and cache.alg check equality with the validation
# file on the same tier).
#
# Metrics to read: the latency histograms of each SnbOp(type) in "QuietMix"
# against "UpdateMix"; the response-time and service-time histograms of
# SnbUpdate (rate-paced: scheduled starts recorded, coordinated omission
# corrected); unchecked_reads (reads during which an update committed);
# transaction.rollbacks and failed commits; off-CPU share and voluntary
# context switches; the cache verdict.
#
# Checks: every update checks its write counters (a failed MATCH fails the
# run); every read checks its result columns, and its checksum (by type,
# validation line and data version) when no update committed during it;
# the counts after the mix and CheckIntegrity.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/ldbc-snb/interactive-mix.alg
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/ldbc-snb.alg calibrated its kinds of
# task.
# Calibrated kinds in this file: CreateIndex, SnbOp(IC11), SnbOp(IC13),
# SnbOp(IC2), SnbOp(IC8), SnbOp(IS1), SnbOp(IS2), SnbOp(IS3), SnbOp(IS4),
# SnbOp(IS5), SnbOp(IS6), SnbOp(IS7).
# Not calibrated: CheckIntegrity, SnbOp(IC1), SnbOp(IC10), SnbOp(IC12),
# SnbOp(IC14), SnbOp(IC3), SnbOp(IC4), SnbOp(IC5), SnbOp(IC6), SnbOp(IC7),
# SnbOp(IC9), SnbUpdate.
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
tasks.per.category=10
task.repeat.count=10
report.metrics=transaction.committed,transaction.rollbacks,transaction.failed_commits,transaction.commit_latency,db.query.execution.latency.millis,page_cache.hits,page_cache.page_faults
log.step=0
task.max.depth.log=2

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

{ "QuietMix"
    [ "ShortReaders" { SnbOp(IS1) SnbOp(IS2) SnbOp(IS3) SnbOp(IS4) SnbOp(IS5) SnbOp(IS6) SnbOp(IS7) } : 60s ] : 4 &
    [ "ComplexReaders" { SnbOp(IC1) SnbOp(IC2) SnbOp(IC3) SnbOp(IC4) SnbOp(IC5) SnbOp(IC6) SnbOp(IC7) SnbOp(IC8) SnbOp(IC9) SnbOp(IC10) SnbOp(IC11) SnbOp(IC12) SnbOp(IC13) SnbOp(IC14) } : 60s ] : 2
}

{ "UpdateMix"
    { "Updates" SnbUpdate } : * : 20/sec &
    [ "ShortReaders" { SnbOp(IS1) SnbOp(IS2) SnbOp(IS3) SnbOp(IS4) SnbOp(IS5) SnbOp(IS6) SnbOp(IS7) } : 60s ] : 4 &
    [ "ComplexReaders" { SnbOp(IC1) SnbOp(IC2) SnbOp(IC3) SnbOp(IC4) SnbOp(IC5) SnbOp(IC6) SnbOp(IC7) SnbOp(IC8) SnbOp(IC9) SnbOp(IC10) SnbOp(IC11) SnbOp(IC12) SnbOp(IC13) SnbOp(IC14) } : 60s ] : 2
}

{ "Counts" QueryAll } : 8
CheckIntegrity
CloseDatabase

RepSumByName
RepSumByPref Short
RepSumByPref Complex
