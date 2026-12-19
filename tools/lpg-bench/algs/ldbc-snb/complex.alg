# ldbc-snb/complex.alg - the interactive complex reads IC1-IC14 (rmp #126; TS-30 Suites).
#
# Purpose: what each complex read costs (friend-of-friend sets, message
# scans, aggregations, the shortest path searches of IC1, IC13 and IC14),
# cold and warm, its plan time, and how throughput scales with concurrent
# readers. Covered: IC1 to IC14, every complex read (rmp #110; IC1, IC10,
# IC12 and IC14 since rmp #206, and IC13 as ANY SHORTEST, no row being -1
# as R-LDBCI's CypherIC13OperationHandler reports zero records).
# Pattern: luceneutil's task categories and Lucene conf/*.alg rounds @
# 0617f58 / 3d903e3, Apache-2.0.
#
# Data: snb: SF0.1 at graph.scale=dev (default), SF1 at --set graph.scale=full
# (rmp #211).
# Parameters: per type, tasks.per.category operations of the official
# validation file (static seed), each repeated task.repeat.count times.
# Load: BulkImport, the R-LDBCI indexes, SnbValidate(500) (each translated
# complex read 24 times against its expected result).
# Round 1: "ColdPass" after EvictOsCache (each selected operation once),
# Warm, "WarmPass" (each 5 times), "ExplainPass" (plan only). Rounds 2-5:
# "Readers", K threads
# x 8/K runs of every type, K = 1, 2, 4, 8, concurrency (column k) = K.
#
# Metrics to read: per SnbOp(type) the latency histogram, the median per
# operation and the mean per type; ExplainPass against WarmPass; Profile is
# not run here (its task draws from QueryMaker, which cannot select one
# type); page_cache hits and misses per read (rmp #110
# FINDING 1501: the hit path dominates IC9, IC5); heap per read; cores used
# and off-CPU share; speedup and serial fraction of "Readers"; hot spots
# with --profile cpu (operator functions) and --profile heap.
#
# Checks: SnbValidate (equality with the validation file, rmp #110's rules;
# a difference fails the run); every read checksum keyed by type, validation
# line and data version, equal on every run, thread and round.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/ldbc-snb/complex.alg
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/ldbc-snb.alg calibrated its kinds of
# task.
# Calibrated kinds in this file: CreateIndex, SnbOp(IC11), SnbOp(IC13),
# SnbOp(IC2), SnbOp(IC8).
# Not calibrated: EvictOsCache, SnbOp(IC1), SnbOp(IC10), SnbOp(IC12),
# SnbOp(IC14), SnbOp(IC3), SnbOp(IC4), SnbOp(IC5), SnbOp(IC6), SnbOp(IC7),
# SnbOp(IC9), SnbValidate, Warm.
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
tasks.per.category=5
task.repeat.count=5
concurrency=k:1:1:2:4:8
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
    CreateIndex(range, node, Message, creationDate)
    CreateIndex(range, node, Person, firstName)
    CreateIndex(range, node, Post, creationDate)
    CreateIndex(range, node, Tag, name)
    CreateIndex(range, node, TagClass, name)
}
SnbValidate(500)

EvictOsCache
{ "ColdPass"
    { SnbOp(IC1) } : 5
    { SnbOp(IC2) } : 5
    { SnbOp(IC3) } : 5
    { SnbOp(IC4) } : 5
    { SnbOp(IC5) } : 5
    { SnbOp(IC6) } : 5
    { SnbOp(IC7) } : 5
    { SnbOp(IC8) } : 5
    { SnbOp(IC9) } : 5
    { SnbOp(IC10) } : 5
    { SnbOp(IC11) } : 5
    { SnbOp(IC12) } : 5
    { SnbOp(IC13) } : 5
    { SnbOp(IC14) } : 5
}
Warm
{ "WarmPass"
    { SnbOp(IC1) } : 25
    { SnbOp(IC2) } : 25
    { SnbOp(IC3) } : 25
    { SnbOp(IC4) } : 25
    { SnbOp(IC5) } : 25
    { SnbOp(IC6) } : 25
    { SnbOp(IC7) } : 25
    { SnbOp(IC8) } : 25
    { SnbOp(IC9) } : 25
    { SnbOp(IC10) } : 25
    { SnbOp(IC11) } : 25
    { SnbOp(IC12) } : 25
    { SnbOp(IC13) } : 25
    { SnbOp(IC14) } : 25
}
{ "ExplainPass"
    { SnbOp(IC1, explain) } : 5
    { SnbOp(IC2, explain) } : 5
    { SnbOp(IC3, explain) } : 5
    { SnbOp(IC4, explain) } : 5
    { SnbOp(IC5, explain) } : 5
    { SnbOp(IC6, explain) } : 5
    { SnbOp(IC7, explain) } : 5
    { SnbOp(IC8, explain) } : 5
    { SnbOp(IC9, explain) } : 5
    { SnbOp(IC10, explain) } : 5
    { SnbOp(IC11, explain) } : 5
    { SnbOp(IC12, explain) } : 5
    { SnbOp(IC13, explain) } : 5
    { SnbOp(IC14, explain) } : 5
}
NewRound

[ "Readers" { SnbOp(IC1) SnbOp(IC2) SnbOp(IC3) SnbOp(IC4) SnbOp(IC5) SnbOp(IC6) SnbOp(IC7) SnbOp(IC8) SnbOp(IC9) SnbOp(IC10) SnbOp(IC11) SnbOp(IC12) SnbOp(IC13) SnbOp(IC14) } : 8 ] : 1
NewRound
[ "Readers" { SnbOp(IC1) SnbOp(IC2) SnbOp(IC3) SnbOp(IC4) SnbOp(IC5) SnbOp(IC6) SnbOp(IC7) SnbOp(IC8) SnbOp(IC9) SnbOp(IC10) SnbOp(IC11) SnbOp(IC12) SnbOp(IC13) SnbOp(IC14) } : 4 ] : 2
NewRound
[ "Readers" { SnbOp(IC1) SnbOp(IC2) SnbOp(IC3) SnbOp(IC4) SnbOp(IC5) SnbOp(IC6) SnbOp(IC7) SnbOp(IC8) SnbOp(IC9) SnbOp(IC10) SnbOp(IC11) SnbOp(IC12) SnbOp(IC13) SnbOp(IC14) } : 2 ] : 4
NewRound
[ "Readers" { SnbOp(IC1) SnbOp(IC2) SnbOp(IC3) SnbOp(IC4) SnbOp(IC5) SnbOp(IC6) SnbOp(IC7) SnbOp(IC8) SnbOp(IC9) SnbOp(IC10) SnbOp(IC11) SnbOp(IC12) SnbOp(IC13) SnbOp(IC14) } : 1 ] : 8

CloseDatabase
RepSumByNameRound
RepSumByName
