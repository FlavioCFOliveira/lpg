# engine/mixed-serial.alg - the tasks of engine/mixed.alg in one order (rmp #601; TS-30 Suites).
#
# Purpose: the proof of equal results that a comparison of engine/mixed.alg
# cannot give. There several threads write at once, so two processes hold
# different data at the same data version, and `lpg-bench compare` does not
# compare the reads of that data. Here one thread runs the same reads and
# writes one after the other: every read is checked, and every check is
# compared across the processes. Its times are not the subject.
# Pattern: engine/mixed.alg.
#
# Load: the synthetic graph and the Range index on (:N {id}). Each cycle adds
# 5 batches of nodes, sets and removes the label Hot and deletes a batch, with
# autocommit and snapshot reads between the writes.
#
# Checks: the load digest; every read's result checksum at its data version;
# the writers check the elements they write; CheckIntegrity at the end.
#
# Run: LPG_BENCH_WORK_DIR=<dir> lpg-bench run algs/engine/mixed-serial.alg
#
# Calibration: none; no figure of this file is reported.

graph.source=synthetic
synthetic.nodes=20000
synthetic.edges=80000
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
log.step=0
task.max.depth.log=2

ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, N, id)
OpenSession

{ "Before" QueryAll } : 100
{ "Cycle"
    { "Writers" AddNodes } : 5
    SetLabel(label=Hot)
    { "Labelled" QueryAll } : 40
    DeleteElements(detach=true)
    { "Snapshot" TxRead(snapshot) } : 10
    RemoveLabel(label=Hot)
    { "After" QueryAll } : 40
} : 12

CloseSession
CheckIntegrity
CloseDatabase

RepSumByName
