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
# the end.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/engine/mixed.alg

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
