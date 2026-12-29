# bolt/writes.alg - writes over Bolt and in process (rmp #518; TS-30 Suites).
#
# Purpose: what the Bolt endpoints add to a write: explicit transactions of
# several statements (the LDBC SNB interactive updates IU1-IU8 from the
# official update streams, as ldbc-snb/updates.alg runs them) and one
# auto-commit statement (BoltInsert), from 1 and from 8 connections.
# Pattern: Lucene conf/indexing.alg (measured writes, then a check) @
# 3d903e3, Apache-2.0.
#
# One transport per run (src/tasks/bolt.rs): bolt.transport=memory (default),
# tcp, or inprocess (no Bolt). The cost of the protocol, with its spread and
# p-value, is a comparison of one build with two transports:
#
#     lpg-bench compare algs/bolt/writes.alg --baseline ../.. --candidate ../.. \
#         --baseline-set bolt.transport=inprocess \
#         --candidate-set bolt.transport=memory
#
# and the same with tcp. The keys of the result checks do not name the
# transport, so a result that differs between the two voids the comparison.
#
# Data: snb: SF0.1 at graph.scale=dev (default), SF1 at --set graph.scale=full.
#
# Metrics to read: per update type and for "Insert" time_ns, cpu_us,
# allocations; records_per_s of "Inserters"; the bytes and calls of the
# transport. A commit waits for fsync: the times mean something only on
# persistent storage.
#
# Checks: the write counters of every statement; then the notes read back
# over the transport against the in-process result, the graph digest
# (updates on one connection, so that identifiers follow one order) and
# CheckIntegrity.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/bolt/writes.alg
# Calibration (rmp #518; docs/evidence/bolt-endpoints): A/A over tcp, 10
# iterations, 2026-12-25: IU2 to IU8 and BoltInsert differ by at most 3.8 %, none significantly;
# IU1 differs by 18.3 % in throughput (p 0.039): draw no conclusion from it.

graph.source=snb
batch.size=1000
memory.cap=256M
snb.tasks.file=../ldbc-snb/snb.tasks
bolt.tasks.file=bolt.tasks
bolt.connections=8
report.metrics=transaction.committed,transaction.commit_latency,log.flushes,log.groups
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

{ "Updates" BoltUpdate } : 2000
GraphDigest
{ "Insert" BoltInsert } : 1000
{ "Notes" BoltQuery(Notes) } : 2
[ "Inserters" { BoltInsert } : 250 ] : 8
{ "NotesAll" BoltQuery(Notes) } : 2
CheckIntegrity

CloseBolt
CloseDatabase
RepSumByName
