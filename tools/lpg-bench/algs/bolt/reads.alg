# bolt/reads.alg - small reads over Bolt and in process, 1 to 16
# connections (rmp #518; TS-30 Suites).
#
# Purpose: what the Bolt endpoints add to a short statement: latency per
# operation, throughput, CPU, allocations and peak heap. The statements are
# the LDBC SNB interactive short reads IS1-IS7 of ldbc-snb/snb.tasks, with
# parameters sampled from the loaded graph (tasks.sample.*): the official
# ones of IS4-IS7 mostly name messages that the loaded graph does not have.
# The messages are drawn from the 20 000 with the lowest identifiers, for
# IS7 of those with a reply: older messages, not a uniform sample.
# Pattern: luceneutil's task categories with per-task medians and category
# means (tasks/*.tasks, LocalTaskSource) and Lucene conf/*.alg rounds @
# 0617f58 / 3d903e3, Apache-2.0.
#
# One transport per run (src/tasks/bolt.rs): bolt.transport=memory (default),
# tcp, or inprocess (no Bolt). The cost of the protocol, with its spread and
# p-value, is a comparison of one build with two transports:
#
#     lpg-bench compare algs/bolt/reads.alg --baseline ../.. --candidate ../.. \
#         --baseline-set bolt.transport=inprocess \
#         --candidate-set bolt.transport=memory
#
# and the same with tcp. The keys of the result checks do not name the
# transport, so a result that differs between the two voids the comparison.
#
# Data: snb: SF0.1 at graph.scale=dev (default), SF1 at --set graph.scale=full.
# Round 1: "First" runs every selected operation once, so that the untimed
# in-process and content checks of a first use are not in what follows;
# then "One", one connection. Rounds 2-6: "Readers", K connections x 400/K
# runs of every type, K = 1, 2, 4, 8, 16 (column k). The connections are
# opened by OpenBolt, in no measured window.
#
# Metrics to read: in "One", per operation time_ns, cpu_us, allocations,
# heap_peak_bytes and the bytes and calls of the transport
# (bolt.client.*, bolt.server.*); for "Readers", records_per_s, cpu_us and
# allocations of the sequence: runs of concurrent tasks share the
# process-wide figures, which are therefore compared on the sequence only.
#
# Checks: every read against its result in process, elements by identifier;
# at first use, the contents of the elements against lpg's JSON Lines
# export.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/bolt/reads.alg
# Calibration (rmp #518; docs/evidence/bolt-endpoints): A/A over tcp, 10
# iterations, 2026-12-25: no category differs by more than 2.0 %, none significantly.

graph.source=snb
batch.size=1000
memory.cap=256M
snb.tasks.file=../ldbc-snb/snb.tasks
tasks.per.category=20
tasks.sample.IS1=MATCH (p:Person) RETURN p.id AS personId ORDER BY personId
tasks.sample.IS2=MATCH (p:Person) RETURN p.id AS personId ORDER BY personId
tasks.sample.IS3=MATCH (p:Person) RETURN p.id AS personId ORDER BY personId
tasks.sample.IS4=MATCH (m:Message) RETURN m.id AS messageId ORDER BY messageId LIMIT 20000
tasks.sample.IS5=MATCH (m:Message) RETURN m.id AS messageId ORDER BY messageId LIMIT 20000
tasks.sample.IS6=MATCH (m:Message) RETURN m.id AS messageId ORDER BY messageId LIMIT 20000
tasks.sample.IS7=MATCH (:Comment)-[:REPLY_OF]->(m:Message) RETURN DISTINCT m.id AS messageId ORDER BY messageId LIMIT 20000
task.repeat.count=20
bolt.connections=16
concurrency=k:1:1:2:4:8:16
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

{ "First"
    { BoltSnb(IS1) } : 20
    { BoltSnb(IS2) } : 20
    { BoltSnb(IS3) } : 20
    { BoltSnb(IS4) } : 20
    { BoltSnb(IS5) } : 20
    { BoltSnb(IS6) } : 20
    { BoltSnb(IS7) } : 20
}
{ "One"
    { BoltSnb(IS1) } : 400
    { BoltSnb(IS2) } : 400
    { BoltSnb(IS3) } : 400
    { BoltSnb(IS4) } : 400
    { BoltSnb(IS5) } : 400
    { BoltSnb(IS6) } : 400
    { BoltSnb(IS7) } : 400
}
NewRound

[ "Readers" { BoltSnb(IS1) BoltSnb(IS2) BoltSnb(IS3) BoltSnb(IS4) BoltSnb(IS5) BoltSnb(IS6) BoltSnb(IS7) } : 400 ] : 1
NewRound
[ "Readers" { BoltSnb(IS1) BoltSnb(IS2) BoltSnb(IS3) BoltSnb(IS4) BoltSnb(IS5) BoltSnb(IS6) BoltSnb(IS7) } : 200 ] : 2
NewRound
[ "Readers" { BoltSnb(IS1) BoltSnb(IS2) BoltSnb(IS3) BoltSnb(IS4) BoltSnb(IS5) BoltSnb(IS6) BoltSnb(IS7) } : 100 ] : 4
NewRound
[ "Readers" { BoltSnb(IS1) BoltSnb(IS2) BoltSnb(IS3) BoltSnb(IS4) BoltSnb(IS5) BoltSnb(IS6) BoltSnb(IS7) } : 50 ] : 8
NewRound
[ "Readers" { BoltSnb(IS1) BoltSnb(IS2) BoltSnb(IS3) BoltSnb(IS4) BoltSnb(IS5) BoltSnb(IS6) BoltSnb(IS7) } : 25 ] : 16

CloseBolt
CloseDatabase
RepSumByNameRound
RepSumByName
