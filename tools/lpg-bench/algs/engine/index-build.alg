# engine/index-build.alg - online index and constraint builds (rmp #124; TS-30 Suites).
#
# Purpose: what an online index build costs alone and with writers in the
# background, and what the background writers lose to it: CreateIndex runs
# Session::create_index and waits until the index is ONLINE (rmp #119).
# Pattern: Lucene conf/basicNRT.alg ("[ Indexing { AddDoc > : * : 100/sec ]
# &" beside the measured work) @ 3d903e3, Apache-2.0; luceneutil
# nrtPerf.py (indexing at a fixed rate) @ 0617f58, Apache-2.0.
#
# Round 1 ("Quiet"): the Range index on (:N {id}) with no other work, then
# the unique constraint, then lookups through the index.
# Round 2 ("Busy"): the same index while "Writers" add nodes at 20 batches
# per second in the background (stopped when "BuildBusy" ends), then the
# exists constraint (online, under the same writers), then lookups.
# The node count of the graph is the property synthetic.nodes; the edges of
# the synthetic source are 0 so that the writers never meet edges.
#
# Metrics to read: elapsedSec of "BuildQuiet" against "BuildBusy";
# index.range.populated; the response time and service time histograms of
# "Writers" (rate-paced: coordinated omission corrected); CPU, heap, read
# and write bytes of the builds; the rec/s and latency of LookupByIndex.
#
# Checks: the load digest of BulkImport; LookupByIndex's result checksums
# per sampled key (equal across rounds while no write runs);
# CheckIntegrity after each round.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/engine/index-build.alg

graph.source=synthetic
synthetic.nodes=200000
synthetic.edges=0
synthetic.types=1
synthetic.skew=0
batch.size=500
tx.size=500
source.forever=true
memory.cap=64M
report.metrics=index.range.populated,index.lookup.populated,index.point.queried,transaction.committed,page_cache.page_faults,page_cache.hits
log.step=0
task.max.depth.log=2

ResetSystemErase
CreateDatabase
BulkImport
{ "BuildQuiet" CreateIndex(range, node, N, id) }
{ "ConstraintQuiet" CreateConstraint(unique, node, N, id) }
OpenSession
{ "Lookups" LookupByIndex(label=N, key=id) > : 2000
CloseSession
CheckIntegrity
CloseDatabase
NewRound

ResetSystemErase
CreateDatabase
BulkImport
{ "Busy"
    { "Writers" AddNodes } : * : 20/sec &
    { "BuildBusy" CreateIndex(range, node, N, id) }
    { "ConstraintBusy" CreateConstraint(exists, node, N, id) }
}
OpenSession
{ "Lookups" LookupByIndex(label=N, key=id) > : 2000
CloseSession
CheckIntegrity
CloseDatabase

RepSumByNameRound
RepSumByName
