# bolt/results.alg - large results, results of elements, and a slow reader
# over Bolt and in process (rmp #518; TS-30 Suites).
#
# Purpose: what the Bolt endpoints cost per row of a large result (Scalars,
# about 286 000 rows at SF0.1) and per element with its contents (Nodes,
# Edges), and that a connection's memory stays bounded while a result far
# larger than the bound is streamed to a slow reader.
# Pattern: Lucene conf/*.alg @ 3d903e3, Apache-2.0.
#
# One transport per run (src/tasks/bolt.rs): bolt.transport=memory (default),
# tcp, or inprocess (no Bolt). The cost of the protocol, with its spread and
# p-value, is a comparison of one build with two transports:
#
#     lpg-bench compare algs/bolt/results.alg --baseline ../.. --candidate ../.. \
#         --baseline-set bolt.transport=inprocess \
#         --candidate-set bolt.transport=memory
#
# and the same with tcp. The keys of the result checks do not name the
# transport, so a result that differs between the two voids the comparison.
#
# In process an element is its identifier; over Bolt it is its contents.
# The difference for Nodes and Edges therefore holds the reading of the
# contents, which `--profile cpu` and `--profile heap` report as a phase of
# its own.
#
# Data: snb: SF0.1 at graph.scale=dev (default), SF1 at --set graph.scale=full.
#
# "First" runs every statement once, so that the untimed in-process and
# content checks of a first use are not in the sequences after it.
#
# Metrics to read: per category time_ns, records_per_s (rows), cpu_us,
# allocations, heap_bytes, heap_peak_bytes; the bytes and calls of the
# transport; for "Slow", bolt.slow.live_bytes, the most live heap above the
# start at a stop of the reader (its elapsed time holds the stops and says
# nothing).
#
# Checks: every result against the in-process one, the contents of the
# elements at first use against lpg's JSON Lines export; BoltSlowRead fails
# when the live heap passes the bound, or when the client received less
# than 4 times the bound, which would prove nothing.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/bolt/results.alg
# Calibration (rmp #518; docs/evidence/bolt-endpoints): A/A over tcp, 10
# iterations, 2026-12-25: no result differs by more than 1.4 %, none significantly.

graph.source=snb
batch.size=1000
memory.cap=256M
bolt.tasks.file=bolt.tasks
bolt.connections=1
log.step=0
task.max.depth.log=1

ResetSystemErase
CreateDatabase
BulkImport
OpenBolt

{ "First" BoltQuery(Scalars) BoltQuery(Nodes) BoltQuery(Edges) BoltQuery(Messages) }
{ "Scalars" BoltQuery(Scalars) } : 10
{ "Nodes" BoltQuery(Nodes) } : 40
{ "Edges" BoltQuery(Edges) } : 20
{ "Slow" BoltSlowRead(Messages, rows=1000, pause=5ms, bound=8M) } : 3

CloseBolt
CloseDatabase
RepSumByName
