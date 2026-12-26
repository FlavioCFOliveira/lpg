# engine/mixed.alg - readers in parallel with writers at a fixed rate (rmp #124; TS-30 Suites).
#
# Purpose: what concurrent writes, label changes and deletes cost the readers
# (latency distribution, throughput, MVCC and lock waits) and what the
# readers cost the writers, against the same reads alone.
# Pattern: Lucene conf/basicNRT.alg ("add at a rate while searching":
# "[ Indexing { AddDoc > : * : 100/sec ] : 2 &" beside "[ Searching
# { Search > : * ] : 4 &") @ 3d903e3, Apache-2.0; luceneutil nrtPerf.py
# (docs per second, search threads, run time) @ 0617f58, Apache-2.0.
#
# Load: the synthetic graph and the Range index on (:N {id}).
# "QuietReads": 4 autocommit readers (QueryAll) and 2 snapshot readers
#   (TxRead(snapshot)) for 30 s, alone.
# "MixedReads": the same readers for 30 s while, in the background,
#   "Writers" add node batches at 20/s, "Labels" set and remove the label
#   Hot on node batches at 10/s (GD02), and "Deletes" detach-delete node
#   batches at 2/s (GD04).
# Writes on the synthetic source address nodes by their id; a batch the
# writers draw may repeat ids already loaded, so adds create duplicates of
# those ids and deletes remove every node of an id.
#
# Metrics to read: the response-time and service-time histograms (p50, p90,
# p99, p99.9, max) of QueryAll and TxRead in "QuietReads" against
# "MixedReads"; rec/s of the readers; the writers' rate kept against the
# rate asked (scheduled starts are recorded); off-CPU share and voluntary
# context switches of the readers (lock and I/O waits); transaction.rollbacks
# and failed commits; the cache verdict.
#
# Checks: the load digest; the readers' result checksums: equal across
# threads and repetitions while no write commits, and in "MixedReads" a read
# during which a write committed is not checked and is counted (rmp #120);
# the writers check the elements they write (records); CheckIntegrity at
# the end. `lpg-bench compare` compares across processes only the reads made
# before the writers start: several threads write at once, so two processes
# hold different data at the same data version (rmp #601).
# engine/mixed-serial.alg gives the proof of equal results for the same tasks.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/engine/mixed.alg
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/engine.alg calibrated its kinds of task.
# Calibrated kinds in this file: AddNodes, BulkImport, CreateIndex.
# Not calibrated: CheckIntegrity, DeleteElements, RemoveLabel, SetLabel.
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
synthetic.nodes=100000
synthetic.edges=400000
synthetic.types=4
synthetic.skew=1.0
batch.size=100
tx.size=100
source.forever=true
memory.cap=64M
tasks.file=mixed.tasks
tasks.sample.Point=MATCH (n:N) RETURN n.id AS id LIMIT 1000
tasks.sample.OneHop=MATCH (n:N) RETURN n.id AS id LIMIT 1000
tasks.sample.TwoHop=MATCH (n:N) RETURN n.id AS id LIMIT 1000
tasks.per.category=20
task.repeat.count=20
report.metrics=transaction.committed,transaction.rollbacks,transaction.failed_commits,transaction.commit_latency,db.query.execution.latency.millis,page_cache.hits,page_cache.page_faults
log.step=0
task.max.depth.log=2

ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, N, id)
OpenSession

{ "QuietReads"
    [ "AutocommitReaders" { QueryAll } : 30s ] : 4 &
    [ "SnapshotReaders" { TxRead(snapshot) } : 30s ] : 2
}

{ "MixedReads"
    { "Writers" AddNodes } : * : 20/sec &
    { "Labels" SetLabel(label=Hot) RemoveLabel(label=Hot) } : * : 10/sec &
    { "Deletes" DeleteElements(detach=true) } : * : 2/sec &
    [ "AutocommitReaders" { QueryAll } : 30s ] : 4 &
    [ "SnapshotReaders" { TxRead(snapshot) } : 30s ] : 2
}

CloseSession
CheckIntegrity
CloseDatabase

RepSumByName
RepSumByPref Autocommit
RepSumByPref Snapshot
