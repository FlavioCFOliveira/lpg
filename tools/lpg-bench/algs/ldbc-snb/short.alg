# ldbc-snb/short.alg - the interactive short reads IS1-IS7 (rmp #126; TS-30 Suites).
#
# Purpose: what each short read costs (point lookups and 1-hop reads around a
# person or a message), cold and warm, its plan time, and how its throughput
# scales with concurrent readers. Covered: IS1 to IS7, every short read
# (rmp #110; IS2 and IS6 since rmp #206).
# Pattern: luceneutil's task categories with per-task medians and category
# means (tasks/*.tasks, LocalTaskSource) and Lucene conf/*.alg rounds @
# 0617f58 / 3d903e3, Apache-2.0.
#
# Data: snb: SF0.1 at graph.scale=dev (default), SF1 at --set graph.scale=full
# (rmp #211).
# Parameters: per type, tasks.per.category operations of the official
# validation file (static seed), each repeated task.repeat.count times.
# Load: BulkImport, the R-LDBCI indexes, then SnbValidate(500): the first 500
# lines of the validation file in order (every translated read type at least
# 17 times, updates IU2, IU3, IU5, IU6, IU7 applied), each read compared with
# its expected result.
# Round 1: "ColdPass" after EvictOsCache (each selected operation once),
# Warm, "WarmPass" (each 20 times), "ExplainPass" (parse, bind and plan
# only). Rounds 2-5: "Readers", K threads x 400/K runs of every type with
# K = 1, 2, 4, 8 and concurrency (column k) = K.
#
# Metrics to read: per SnbOp(type) the latency histogram (p50 ... max), rec/s,
# the median per operation and the mean per type (labels); ExplainPass
# against WarmPass (plan against execution); page_cache hits and faults;
# the cache verdict of the cold pass; speedup, efficiency and Karp-Flatt
# serial fraction of "Readers"; CPU and heap per read.
#
# Checks: SnbValidate (equality with the validation file for every
# translated type, rmp #110's rules; a difference fails the run); every read
# checksum keyed by type, validation line and data version, equal on every
# run, thread and round.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/ldbc-snb/short.alg
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/ldbc-snb.alg calibrated its kinds of
# task.
# Calibrated kinds in this file: CreateIndex, SnbOp(IS1), SnbOp(IS2),
# SnbOp(IS3), SnbOp(IS4), SnbOp(IS5), SnbOp(IS6), SnbOp(IS7).
# Not calibrated: EvictOsCache, SnbValidate, Warm.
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
tasks.per.category=20
task.repeat.count=20
concurrency=k:1:1:2:4:8
report.metrics=page_cache.hits,page_cache.page_faults,page_cache.evictions,db.query.execution.latency.millis,index.range.queried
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
    { SnbOp(IS1) } : 20
    { SnbOp(IS2) } : 20
    { SnbOp(IS3) } : 20
    { SnbOp(IS4) } : 20
    { SnbOp(IS5) } : 20
    { SnbOp(IS6) } : 20
    { SnbOp(IS7) } : 20
}
Warm
{ "WarmPass"
    { SnbOp(IS1) } : 400
    { SnbOp(IS2) } : 400
    { SnbOp(IS3) } : 400
    { SnbOp(IS4) } : 400
    { SnbOp(IS5) } : 400
    { SnbOp(IS6) } : 400
    { SnbOp(IS7) } : 400
}
{ "ExplainPass"
    { SnbOp(IS1, explain) } : 20
    { SnbOp(IS2, explain) } : 20
    { SnbOp(IS3, explain) } : 20
    { SnbOp(IS4, explain) } : 20
    { SnbOp(IS5, explain) } : 20
    { SnbOp(IS6, explain) } : 20
    { SnbOp(IS7, explain) } : 20
}
NewRound

[ "Readers" { SnbOp(IS1) SnbOp(IS2) SnbOp(IS3) SnbOp(IS4) SnbOp(IS5) SnbOp(IS6) SnbOp(IS7) } : 400 ] : 1
NewRound
[ "Readers" { SnbOp(IS1) SnbOp(IS2) SnbOp(IS3) SnbOp(IS4) SnbOp(IS5) SnbOp(IS6) SnbOp(IS7) } : 200 ] : 2
NewRound
[ "Readers" { SnbOp(IS1) SnbOp(IS2) SnbOp(IS3) SnbOp(IS4) SnbOp(IS5) SnbOp(IS6) SnbOp(IS7) } : 100 ] : 4
NewRound
[ "Readers" { SnbOp(IS1) SnbOp(IS2) SnbOp(IS3) SnbOp(IS4) SnbOp(IS5) SnbOp(IS6) SnbOp(IS7) } : 50 ] : 8

CloseDatabase
RepSumByNameRound
RepSumByName
