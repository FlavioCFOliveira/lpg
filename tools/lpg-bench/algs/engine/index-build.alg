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
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/engine.alg calibrated its kinds of task.
# Calibrated kinds in this file: AddNodes, BulkImport, CreateIndex,
# LookupByIndex.
# Not calibrated: CheckIntegrity, CreateConstraint.
# Smallest input with a stable A/A cv (at most 5 % over 20 processes):
# synthetic graphs of 20 000 nodes and 80 000 edges (the smaller of the two
# calibrated sizes, 20 000 and 80 000 nodes) for ScanLabel (cv 1.3 %),
# AddNodes with tx.size 100 (2.3 %), Checkpoint (1.3 %), GraphDigest
# (1.2 %), BulkImport (3.4 %) and 2-hop Expand in batches of 100 (3.2 %;
# 6.3 % at 80 000 nodes). Batches of 100 indexed lookups (LookupByIndex)
# stay at 5.7 % at both sizes: not stable by this rule.
# Smallest repetition count: 13 runs per measured task (warm.skip 3 + 10
# kept): the cv from 10 kept runs is within 0.9 points of the cv from 20 for
# every calibrated task; 3 kept runs suffice except for Checkpoint (5.5 % at
# 20 000 nodes).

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
