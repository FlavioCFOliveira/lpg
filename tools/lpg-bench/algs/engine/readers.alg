# engine/readers.alg - readers beside the committer, garbage collection and an index build (rmp #22; TS-30 Suites).
#
# Purpose: what readers of the compressed leaves lose while the committer
# writes, while garbage collection removes the old versions, and while an
# index is built online. mixed.alg covers inserts, label changes and deletes
# together at one cap. Unverified point 4 of TS-30.
# Pattern: Lucene conf/basicNRT.alg @ 3d903e3, Apache-2.0.
#
# Load: the synthetic graph (1 M nodes, 4 M edges), then close.
# "IndexBuild", memory.cap at 1 %: 4 scans of (:N) alone, then the same scans
#   on 4 threads while the Range index on (:N {id}) is built.
# Rounds 1-4: memory.cap 1 %, 10 %, 1 %, 10 %; tuning.gc_interval 1h in the
#   first two (no collection during the round) and 100ms in the last two. Per
#   round, 4 threads of one-hop expansions from random nodes for 10 s:
#   "Alone", then "BesideUpdates" while a writer sets a property on 20
#   batches of 100 nodes per second.
# The cost of the committer is "BesideUpdates" against "Alone" in rounds 1-2;
# the cost of garbage collection is rounds 3-4 against 1-2 at the same cap.
# The updates stay in the database, so later rounds read a larger one: read
# each "BesideUpdates" against the "Alone" of its own round first.
#
# Metrics to read: rec/s, response-time histogram (p50, p99, max) and off-CPU
# share of the expansions; page_cache.hits and page_faults;
# transaction.versions_kept (that collection ran, or did not); the rate the
# writer kept; elapsedSec of "Build".
#
# Checks: the load digest; the readers' checksums while no write commits;
# CheckIntegrity at the end.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/engine/readers.alg
#
# Not calibrated: this file has had no A/A run (rmp #22). Read the cv and n of
# every figure before drawing a conclusion from it.

graph.source=synthetic
synthetic.nodes=1000000
synthetic.edges=4000000
synthetic.types=4
synthetic.skew=1.0
batch.size=100
tx.size=100
source.forever=true
memory.cap=256M
report.metrics=transaction.committed,transaction.rollbacks,transaction.versions_kept,page_cache.hits,page_cache.page_faults,page_cache.evictions,index.range.populated
log.step=0
task.max.depth.log=2

ResetSystemErase
CreateDatabase
BulkImport
CloseDatabase

SetProp(memory.cap, 1%)
OpenDatabase
OpenSession
{ "IndexBuild"
    [ "ScansAlone" { ScanLabel(label=N) } : 4 ] : 4
    { "ScansAndBuild"
        [ "ScansBesideBuild" { ScanLabel(label=N) } : * ] : 4 &
        { "Build" CreateIndex(range, node, N, id) }
    }
}
CloseSession
CloseDatabase

SetProp(memory.cap, cap:1%:10%:1%:10%)
SetProp(tuning.gc_interval, gc:1h:1h:100ms:100ms)
{ "Rounds"
    OpenDatabase
    OpenSession
    [ "Alone" { Expand(1, T0, out, sample=MATCH (n:N) RETURN n.id) } : 10s ] : 4
    { "WithUpdates"
        { "Updates" UpdateProps(prop=u, type=int) } : * : 20/sec &
        [ "BesideUpdates" { Expand(1, T0, out, sample=MATCH (n:N) RETURN n.id) } : 10s ] : 4
    }
    CloseSession
    CloseDatabase
    NewRound
} : 4

OpenDatabase
CheckIntegrity
CloseDatabase

RepSumByNameRound
RepSumByName
