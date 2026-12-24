graph.source=snb
batch.size=1000
memory.cap=256M
snb.tasks.file=snb.tasks
tasks.per.category=20
task.repeat.count=20
log.step=0
task.max.depth.log=1
ResetSystemErase
CreateDatabase
BulkImport
{ "MsgScan" LookupByIndex(label=Message, key=id) } : 10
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
Warm
{ "S1" { SnbOp(IS1) SnbOp(IS2) SnbOp(IS3) SnbOp(IS4) SnbOp(IS5) SnbOp(IS6) SnbOp(IS7) } } : 3000
{ "C1" { SnbOp(IC1) SnbOp(IC2) SnbOp(IC3) SnbOp(IC4) SnbOp(IC5) SnbOp(IC6) SnbOp(IC7) SnbOp(IC8) SnbOp(IC9) SnbOp(IC10) SnbOp(IC11) SnbOp(IC12) SnbOp(IC13) SnbOp(IC14) } } : 6
[ "S4" { { SnbOp(IS1) SnbOp(IS2) SnbOp(IS3) SnbOp(IS4) SnbOp(IS5) SnbOp(IS6) SnbOp(IS7) } } : 1500 ] : 4
{ "Point" LookupByIndex(label=Person, key=id) } : 10000
{ "Scan" ScanLabel(label=Message) } : 3
{ "Edges" Expand(1, HAS_CREATOR, out, label=Message) } : 3000
CheckIntegrity
GraphDigest
CloseDatabase
RepSumByName
