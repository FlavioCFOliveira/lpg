# ab-recovery.alg: crash recovery (as algs/engine/recovery.alg, its two larger rounds)
graph.source=synthetic
synthetic.nodes=100000
synthetic.edges=400000
synthetic.types=4
synthetic.skew=1.0
batch.size=1000
memory.cap=64M
tuning.checkpoint_commits=1000000
tuning.checkpoint_interval=1h
tuning.checkpoint_wal_bytes=4G
log.step=0
task.max.depth.log=1

ResetSystemErase
CreateDatabase
BulkImport
Recover(1000)
CheckIntegrity
GraphDigest
CloseDatabase
NewRound

ResetSystemErase
CreateDatabase
BulkImport
Recover(10000)
CheckIntegrity
GraphDigest
CloseDatabase

RepSumByNameRound
RepSumByName
