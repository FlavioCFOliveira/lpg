# gql/catalog.alg - catalog, session and transaction statements (rmp #598; TS-30 Suites).
#
# Purpose: what a catalog change, a session command and an explicit
# transaction cost, in the presence of a loaded graph.
# Pattern: luceneutil's fixed task files and its selection of tasks
# (tasks/*.tasks, LocalTaskSource @ 0617f58) and the search rounds of Lucene
# conf/standard.alg @ 3d903e3, both Apache-2.0.
#
# Data: the synthetic graph with typed properties (synthetic.props=true),
# drawn from the static seed: no dataset is needed.
# Sequences: each creates, uses and drops its objects, 23 times.
#
# Metrics to read: per GqlWrite category, the median time, the log bytes
# and the syncs (persistent storage only).
#
# Checks: the elements each statement writes (catalog.tasks), and the rows
# of the statements that read what the ones before them did.
#
# Run: LPG_BENCH_WORK_DIR=<dir> lpg-bench run algs/gql/catalog.alg
# Smoke round, whose figures mean nothing (tests/framework/b598_gql.rs runs
# it): add --set synthetic.nodes=300 --set synthetic.edges=1200
#
# Calibration: this file was not compared A/A; its size and its repetitions
# are the calibrated ones of algs/calibration/engine.alg (20 000 nodes,
# 80 000 edges, 23 runs of which warm.skip drops 3, warmup.sec=0).

graph.source=synthetic
synthetic.nodes=20000
synthetic.edges=80000
synthetic.types=4
synthetic.skew=0.5
synthetic.props=true
batch.size=1000
memory.cap=256M
source.forever=false
tasks.file=catalog.tasks
task.repeat.count=23
warmup.sec=0
report.metrics=page_cache.hits,page_cache.page_faults,db.query.execution.latency.millis,store.spill_bytes
log.step=0
task.max.depth.log=1

ResetSystemErase
CreateDatabase
BulkImport
OpenSession
{ "Schemas"
    GqlWrite(category=GC01_CreateSchema)
    GqlWrite(category=GC02_CreateSchemaAgain)
    GqlWrite(category=GC01_DropSchema)
} : 23
{ "OpenGraphs"
    GqlWrite(category=GC04_CreateGraph)
    GqlWrite(category=GC05_CreateGraphAgain)
    GqlWrite(category=GQ01_InsertInGraph)
    GqlWrite(category=GC04_DropGraph)
} : 23
{ "ClosedGraphs"
    GqlWrite(category=GC03_CreateGraphType)
    GqlWrite(category=GG02_CreateClosedGraph)
    GqlWrite(category=GG02_InsertInClosedGraph)
    GqlWrite(category=GG04_CreateGraphLike)
    GqlWrite(category=GG05_CopyGraph)
    GqlWrite(category=GG05_ReadCopy)
    GqlWrite(category=GG04_DropGraphLike)
    GqlWrite(category=GG05_DropCopy)
    GqlWrite(category=GG02_DropClosedGraph)
    GqlWrite(category=GC03_DropGraphType)
    GqlWrite(category=GG03_InlineType)
    GqlWrite(category=GG03_DropInline)
} : 23
{ "Mixed"
    GqlWrite(category=GP18_MixedStatement)
    GqlWrite(category=GP18_DropMixed)
} : 23
{ "Sessions"
    GqlWrite(category=GS15_SetTimeZone)
    GqlWrite(category=GS15_ReadTimeZone)
    GqlWrite(category=GS07_ResetTimeZone)
    GqlWrite(category=GS04_ResetAll)
} : 23
{ "Transactions"
    GqlWrite(category=GT01_StartTransaction)
    GqlWrite(category=GD01_InsertInTransaction)
    GqlWrite(category=GT01_Rollback)
    GqlWrite(category=GT01_AfterRollback)
} : 23
CloseSession
CloseDatabase

RepSumByName
