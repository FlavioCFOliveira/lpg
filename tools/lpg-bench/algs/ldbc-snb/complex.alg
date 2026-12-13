# ldbc-snb/complex.alg - the interactive complex reads IC1-IC14 (rmp #126; TS-30 Suites).
#
# Purpose: what each complex read costs (friend-of-friend sets, message
# scans, aggregations, the IC13 shortest path through ALG-013), cold and
# warm, its plan time, and how throughput scales with concurrent readers.
# Covered: IC2, IC3, IC4, IC5, IC6, IC7, IC8, IC9, IC11 and IC13, the
# complex reads rmp #110 translated (IC13 as its endpoints, then lpg's
# routine gds.unweightedShortestPaths.stream, no row being -1, rmp #110
# DECISION 1237). Not covered, not expressible in lpg's GQL (rmp #110
# FINDINGs; reasons in lpg src/suites/ldbc_snb/<type>.gql): IC1 (COLLECT_LIST
# GF10, list values GV50, shortest path G005 with G018, quantified edges G036
# with G060, a sort before OPTIONAL MATCH needing NEXT GQ20), IC10 (no epoch
# millisecond to temporal conversion nor component extraction; LET GQ09,
# NEXT GQ20), IC12 (HAS_TYPE|IS_SUBCLASS_OF*0.., G036 with G061; GF10, GV50),
# IC14 (allShortestPaths G005 with G017, KNOWS*0.., GF04, GV50, GF10, FOR
# over paths).
# Pattern: luceneutil's task categories and Lucene conf/*.alg rounds @
# 0617f58 / 3d903e3, Apache-2.0.
#
# Data: snb:quick (SF0.1), or --set graph.source=snb:monster (SF1).
# Parameters: per type, tasks.per.category operations of the official
# validation file (static seed), each repeated task.repeat.count times.
# Load: BulkImport, the R-LDBCI indexes, SnbValidate(500) (each translated
# complex read 24 times against its expected result).
# Round 1: "ColdPass" after EvictOsCache (each selected operation once),
# Warm, "WarmPass" (each 5 times), "ExplainPass" (plan only; IC13 is two
# statements and a call, so it has none). Rounds 2-5: "Readers", K threads
# x 8/K runs of every type, K = 1, 2, 4, 8, concurrency (column k) = K.
#
# Metrics to read: per SnbOp(type) the latency histogram, the median per
# operation and the mean per type; ExplainPass against WarmPass; Profile is
# not run here (its task draws from QueryMaker, whose task file cannot hold
# IC13 or select one type); page_cache hits and misses per read (rmp #110
# FINDING 1501: the hit path dominates IC9, IC5); heap per read; cores used
# and off-CPU share; speedup and serial fraction of "Readers"; hot spots
# with --profile cpu (operator functions) and --profile heap.
#
# Checks: SnbValidate (equality with the validation file, rmp #110's rules;
# a difference fails the run); every read checksum keyed by type, validation
# line and data version, equal on every run, thread and round.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/ldbc-snb/complex.alg

graph.source=snb:quick
batch.size=1000
memory.cap=256M
snb.tasks.file=snb.tasks
tasks.per.category=5
task.repeat.count=5
concurrency=k:1:1:2:4:8
report.metrics=page_cache.hits,page_cache.page_faults,page_cache.evictions,db.query.execution.latency.millis,algorithm.compute.duration,store.spill_bytes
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
    { SnbOp(IC2) } : 5
    { SnbOp(IC3) } : 5
    { SnbOp(IC4) } : 5
    { SnbOp(IC5) } : 5
    { SnbOp(IC6) } : 5
    { SnbOp(IC7) } : 5
    { SnbOp(IC8) } : 5
    { SnbOp(IC9) } : 5
    { SnbOp(IC11) } : 5
    { SnbOp(IC13) } : 5
}
Warm
{ "WarmPass"
    { SnbOp(IC2) } : 25
    { SnbOp(IC3) } : 25
    { SnbOp(IC4) } : 25
    { SnbOp(IC5) } : 25
    { SnbOp(IC6) } : 25
    { SnbOp(IC7) } : 25
    { SnbOp(IC8) } : 25
    { SnbOp(IC9) } : 25
    { SnbOp(IC11) } : 25
    { SnbOp(IC13) } : 25
}
{ "ExplainPass"
    { SnbOp(IC2, explain) } : 5
    { SnbOp(IC3, explain) } : 5
    { SnbOp(IC4, explain) } : 5
    { SnbOp(IC5, explain) } : 5
    { SnbOp(IC6, explain) } : 5
    { SnbOp(IC7, explain) } : 5
    { SnbOp(IC8, explain) } : 5
    { SnbOp(IC9, explain) } : 5
    { SnbOp(IC11, explain) } : 5
}
NewRound

[ "Readers" { SnbOp(IC2) SnbOp(IC3) SnbOp(IC4) SnbOp(IC5) SnbOp(IC6) SnbOp(IC7) SnbOp(IC8) SnbOp(IC9) SnbOp(IC11) SnbOp(IC13) } : 8 ] : 1
NewRound
[ "Readers" { SnbOp(IC2) SnbOp(IC3) SnbOp(IC4) SnbOp(IC5) SnbOp(IC6) SnbOp(IC7) SnbOp(IC8) SnbOp(IC9) SnbOp(IC11) SnbOp(IC13) } : 4 ] : 2
NewRound
[ "Readers" { SnbOp(IC2) SnbOp(IC3) SnbOp(IC4) SnbOp(IC5) SnbOp(IC6) SnbOp(IC7) SnbOp(IC8) SnbOp(IC9) SnbOp(IC11) SnbOp(IC13) } : 2 ] : 4
NewRound
[ "Readers" { SnbOp(IC2) SnbOp(IC3) SnbOp(IC4) SnbOp(IC5) SnbOp(IC6) SnbOp(IC7) SnbOp(IC8) SnbOp(IC9) SnbOp(IC11) SnbOp(IC13) } : 1 ] : 8

CloseDatabase
RepSumByNameRound
RepSumByName
