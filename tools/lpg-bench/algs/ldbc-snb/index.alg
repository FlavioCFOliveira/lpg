# ldbc-snb/index.alg - the indexes of the reference schema (rmp #126; TS-30 Suites).
#
# Purpose: what each index of R-LDBCI's schema costs to build online on the
# loaded social network, and what it gives the short reads that use it:
# the reads run before and after the indexes, with the same parameters.
# Indexes: R-LDBCI cypher/scripts/indices.cypher @ 11db98c (Apache-2.0)
# as sprint 9 creates them (Range indexes; lpg src/test_support/datasets/
# ldbc_snb_tests.rs INDEXES, rmp #110): the id of City, Comment, Country,
# Forum, Message, Organisation, Person, Post, Tag, and Country(name),
# Message(creationDate), Person(firstName), Post(creationDate), Tag(name),
# TagClass(name).
# Pattern: Lucene conf/indexing.alg (load, then measured maintenance) @
# 3d903e3, Apache-2.0.
#
# Data: snb: SF0.1 at graph.scale=dev (default), SF1 at --set graph.scale=full
# (rmp #211).
# Sequence: BulkImport; "ReadsNoIndex" (IS1, IS3, IS4, IS5, IS7, 20 official
# parameter sets each, once); "Indexes": one named build per index;
# "ReadsIndexed" (the same reads, 20 times each); CheckIntegrity.
#
# Metrics to read: elapsedSec, CPU, heap, read and write bytes of each index
# build (Idx*); index.range.populated; the latency of each SnbOp type before
# and after the indexes; index.range.queried.
#
# Checks: the load digest; each read's checksum is keyed by type, validation
# line and data version, and building an index changes no data, so every
# read must return the same rows before and after the indexes;
# CheckIntegrity.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/ldbc-snb/index.alg
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/ldbc-snb.alg calibrated its kinds of
# task.
# Calibrated kinds in this file: CreateIndex, SnbOp(IS1), SnbOp(IS3),
# SnbOp(IS4), SnbOp(IS5), SnbOp(IS7).
# Not calibrated: CheckIntegrity.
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
report.metrics=index.range.populated,index.range.queried,index.point.queried,page_cache.hits,page_cache.page_faults
log.step=0
task.max.depth.log=2

ResetSystemErase
CreateDatabase
BulkImport

{ "ReadsNoIndex"
    { SnbOp(IS1) } : 20
    { SnbOp(IS3) } : 20
    { SnbOp(IS4) } : 20
    { SnbOp(IS5) } : 20
    { SnbOp(IS7) } : 20
}

{ "Indexes"
    { "IdxCityId" CreateIndex(range, node, City, id) }
    { "IdxCommentId" CreateIndex(range, node, Comment, id) }
    { "IdxCountryId" CreateIndex(range, node, Country, id) }
    { "IdxForumId" CreateIndex(range, node, Forum, id) }
    { "IdxMessageId" CreateIndex(range, node, Message, id) }
    { "IdxOrganisationId" CreateIndex(range, node, Organisation, id) }
    { "IdxPersonId" CreateIndex(range, node, Person, id) }
    { "IdxPostId" CreateIndex(range, node, Post, id) }
    { "IdxTagId" CreateIndex(range, node, Tag, id) }
    { "IdxCountryName" CreateIndex(range, node, Country, name) }
    { "IdxMessageCreationDate" CreateIndex(range, node, Message, creationDate) }
    { "IdxPersonFirstName" CreateIndex(range, node, Person, firstName) }
    { "IdxPostCreationDate" CreateIndex(range, node, Post, creationDate) }
    { "IdxTagName" CreateIndex(range, node, Tag, name) }
    { "IdxTagClassName" CreateIndex(range, node, TagClass, name) }
}

{ "ReadsIndexed"
    { SnbOp(IS1) } : 400
    { SnbOp(IS3) } : 400
    { SnbOp(IS4) } : 400
    { SnbOp(IS5) } : 400
    { SnbOp(IS7) } : 400
}

CheckIntegrity
CloseDatabase

RepSumByName
RepSumByPref Idx
