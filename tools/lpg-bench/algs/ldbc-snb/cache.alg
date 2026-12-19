# ldbc-snb/cache.alg - the read mix under small memory caps (rmp #126, #192; NFR-PERF-005; TS-30 Suites).
#
# Purpose: how the short and complex reads behave when the memory cap is a
# small part of the database (NFR-PERF-005: 1 % and 10 % of the database
# size; 100 % as the reference that shows the knee): buffer-pool and OS-cache
# hit ratios, thrashing, disk reads, unused evictions, and the knee where
# more cache stops paying back.
# Pattern: luceneutil cold runs (benchUtil.py :1226) @ 0617f58, Apache-2.0;
# rmp #110 FINDING 1501 (the 16 MiB cap caused every miss of IC3, IC5, IC6,
# IC9 and cost 7-15 %, IC7 45 %).
#
# Data: snb: SF0.1 at graph.scale=dev (default), SF1 at --set graph.scale=full
# (rmp #211).
# Load (cap 256M): BulkImport, the R-LDBCI indexes, SnbValidate(500), close.
# Rounds 1-3: memory.cap 1 %, 10 % and 100 % of the database files (SetProp
# after the load: a percentage needs the files). Per round: EvictOsCache,
# "ShortCold" and "ComplexCold" (every selected operation once), Warm,
# "ShortWarm" and "ComplexWarm" (each operation 3 times).
#
# Metrics to read: the cache column of each named pass (thrashing,
# disk-bound, pool-bound, cached, with the rule and figures); pool and
# OS-cache hit ratios, evictions per fault, the unused-eviction share;
# fincore residency (cache.residency); the CacheSweep tables (faults per
# operation by cap, the knee); per SnbOp(type) latency by round; refusals
# (51N72) at 1 % are reported, not hidden; read_bytes (persistent storage
# only).
#
# Checks: SnbValidate (equality with the validation file; a difference fails
# the run); every read checksum keyed by type, validation line and data
# version: no write runs after the validation, so every cap must give the
# same rows.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/ldbc-snb/cache.alg
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/ldbc-snb.alg calibrated its kinds of
# task.
# Calibrated kinds in this file: CreateIndex, SnbOp(IC11), SnbOp(IC13),
# SnbOp(IC2), SnbOp(IC8), SnbOp(IS1), SnbOp(IS2), SnbOp(IS3), SnbOp(IS4),
# SnbOp(IS5), SnbOp(IS6), SnbOp(IS7).
# Not calibrated: CacheSweep, EvictOsCache, SnbOp(IC1), SnbOp(IC10),
# SnbOp(IC12), SnbOp(IC14), SnbOp(IC3), SnbOp(IC4), SnbOp(IC5), SnbOp(IC6),
# SnbOp(IC7), SnbOp(IC9), SnbValidate, Warm.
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
task.repeat.count=3
cache.residency=true
report.metrics=page_cache.hits,page_cache.page_faults,page_cache.evictions,page_cache.evicted_unused,page_cache.evicted_reused,page_cache.flushes,page_cache.accounted_bytes,store.spill_bytes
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
CloseDatabase
SetProp(memory.cap, cap:1%:10%:100%)

{ "CapRounds"
    EvictOsCache
    OpenDatabase
    { "ShortCold"
        { SnbOp(IS1) } : 5
        { SnbOp(IS2) } : 5
        { SnbOp(IS3) } : 5
        { SnbOp(IS4) } : 5
        { SnbOp(IS5) } : 5
        { SnbOp(IS6) } : 5
        { SnbOp(IS7) } : 5
    }
    { "ComplexCold"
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
    { "ShortWarm"
        { SnbOp(IS1) } : 15
        { SnbOp(IS2) } : 15
        { SnbOp(IS3) } : 15
        { SnbOp(IS4) } : 15
        { SnbOp(IS5) } : 15
        { SnbOp(IS6) } : 15
        { SnbOp(IS7) } : 15
    }
    { "ComplexWarm"
        { SnbOp(IC1) } : 15
        { SnbOp(IC2) } : 15
        { SnbOp(IC3) } : 15
        { SnbOp(IC4) } : 15
        { SnbOp(IC5) } : 15
        { SnbOp(IC6) } : 15
        { SnbOp(IC7) } : 15
        { SnbOp(IC8) } : 15
        { SnbOp(IC9) } : 15
        { SnbOp(IC10) } : 15
        { SnbOp(IC11) } : 15
        { SnbOp(IC12) } : 15
        { SnbOp(IC13) } : 15
        { SnbOp(IC14) } : 15
    }
    CloseDatabase
    NewRound
} : 3

CacheSweep(ShortCold)
CacheSweep(ComplexCold)
CacheSweep(ShortWarm)
CacheSweep(ComplexWarm)
RepSumByNameRound
RepSumByName
