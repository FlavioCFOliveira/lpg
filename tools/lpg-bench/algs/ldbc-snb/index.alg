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
