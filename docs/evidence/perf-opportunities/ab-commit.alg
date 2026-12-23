graph.source=synthetic
synthetic.nodes=64000
synthetic.edges=0
synthetic.types=1
synthetic.skew=0
batch.size=1000
source.forever=true
memory.cap=256M
tx.size=10
log.step=0
task.max.depth.log=1
ResetSystemErase
CreateDatabase
{ "W1" AddNodes } : 100
[ "W7" { "W7in" AddNodes } : 60 ] : 7
Checkpoint
CheckIntegrity
GraphDigest
CloseDatabase
RepSumByName
