graph.source=portal-base
graph.scale=dev
batch.size=1000
memory.cap=256M
tasks.file=queries.tasks
tasks.sample.TwoHop=MATCH (e:`Entity`)-[:`CONTRACTS`]->(c:`Contract`) RETURN DISTINCT e.`key` AS key ORDER BY key LIMIT 2000
tasks.per.category=10
task.repeat.count=20
report.metrics=page_cache.hits,page_cache.page_faults,page_cache.evictions,page_cache.evicted_unused,db.query.execution.latency.millis,index.range.queried,store.spill_bytes
log.step=0
task.max.depth.log=1
ResetSystemErase
CreateDatabase
BulkImport
PortalBaseOracle(digest)
PortalBaseOracle(figures)
OpenSession
{ "NifScan" LookupByIndex(label=Entity, key=nif, sample=MATCH (e:Entity) WHERE e.nif IS NOT NULL RETURN e.nif AS nif ORDER BY nif LIMIT 1000) } : 5
{ "ContractScan" LookupByIndex(label=Contract, key=idcontrato) } : 5
CloseSession
{ "IndexNif" CreateIndex(range, node, Entity, nif) }
{ "IndexContract" CreateIndex(range, node, Contract, idcontrato) }
{ "IndexKey" CreateIndex(range, node, Entity, key) }
Warm
OpenSession
{ "WarmPass" QueryAll } : 57
{ "ContractIndex" LookupByIndex(label=Contract, key=idcontrato) } : 10000
CloseSession
SetProp(memory.cap, 2G)
CloseDatabase
OpenDatabase
OpenSession
{ "Matching" Algorithm(163, concurrency=1, nodeLabels=gql:RETURN ['Entity', 'Contract'], relationshipTypes=gql:RETURN ['CONTRACTS', 'AWARDED_TO', 'INVITED_TO']) } : 3
CloseSession
CheckIntegrity
GraphDigest
CloseDatabase
RepSumByName
