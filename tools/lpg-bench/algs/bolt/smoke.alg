# bolt/smoke.alg - every Bolt task once on the smallest data (rmp #518).
#
# Purpose: that the endpoint suites work end to end, in each transport:
# --set bolt.transport=inprocess|memory|tcp. Its figures mean nothing.
# Pattern: Lucene conf/micro-standard.alg @ 3d903e3, Apache-2.0.
#
# Data: snb: SF0.1, the smallest official scale; it is read for its
# contents, so that every kind of property the suites meet is compared.
#
# Checks: those of reads.alg, results.alg and writes.alg.
#
# Run: LPG_BENCH_WORK_DIR=<dir> lpg-bench run algs/bolt/smoke.alg

graph.source=snb
batch.size=1000
memory.cap=256M
snb.tasks.file=../ldbc-snb/snb.tasks
bolt.tasks.file=bolt.tasks
tasks.per.category=3
tasks.sample.IS1=MATCH (p:Person) RETURN p.id AS personId ORDER BY personId
tasks.sample.IS2=MATCH (p:Person) RETURN p.id AS personId ORDER BY personId
tasks.sample.IS3=MATCH (p:Person) RETURN p.id AS personId ORDER BY personId
tasks.sample.IS4=MATCH (m:Message) RETURN m.id AS messageId ORDER BY messageId LIMIT 20000
tasks.sample.IS5=MATCH (m:Message) RETURN m.id AS messageId ORDER BY messageId LIMIT 20000
tasks.sample.IS6=MATCH (m:Message) RETURN m.id AS messageId ORDER BY messageId LIMIT 20000
tasks.sample.IS7=MATCH (:Comment)-[:REPLY_OF]->(m:Message) RETURN DISTINCT m.id AS messageId ORDER BY messageId LIMIT 20000
task.repeat.count=2
bolt.connections=4
warmup.sec=0
warm.skip=0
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
OpenBolt

{ "Reads"
    { BoltSnb(IS1) } : 6
    { BoltSnb(IS2) } : 6
    { BoltSnb(IS3) } : 6
    { BoltSnb(IS4) } : 6
    { BoltSnb(IS5) } : 6
    { BoltSnb(IS6) } : 6
    { BoltSnb(IS7) } : 6
}
[ "Readers" { BoltSnb(IS1) BoltSnb(IS2) BoltSnb(IS7) } : 6 ] : 4
{ "Scalars" BoltQuery(Scalars) } : 2
{ "Nodes" BoltQuery(Nodes) } : 2
{ "Edges" BoltQuery(Edges) } : 2
{ "Slow" BoltSlowRead(Messages, rows=1000, pause=5ms, bound=8M) } : 1
{ "Updates" BoltUpdate } : 100
[ "Inserters" { BoltInsert } : 10 ] : 4
{ "Notes" BoltQuery(Notes) } : 2
CheckIntegrity

CloseBolt
CloseDatabase
RepSumByName
