# portal-base/queries.alg - the rmp #109 oracle queries, lookups and 2-hop reads (rmp #125; TS-30 Suites).
#
# Purpose: what lpg's query engine costs on the procurement graph: the
# aggregations of the sprint 9 oracle (contracts and summed price per
# contracting entity, awardee, CPV division, NUTS, procedure type and year;
# the awardee degree distribution; the top-k awardees and contracting
# entities), 2-hop entity -> contract -> awardee reads, and point lookups by
# NIF and by contract id without and with an index; each by memory cap,
# cold and warm, with the phase split (Explain: parse, bind and plan;
# Profile: per-operator execution).
# Pattern: luceneutil's fixed task files on its Wikipedia corpus
# (tasks/wikimedium.10M.tasks; LocalTaskSource selection) and Lucene
# conf/standard.alg (search rounds after a load) @ 0617f58 / 3d903e3,
# Apache-2.0.
#
# Data: portal-base: the 2025 files and the entities at graph.scale=dev
# (default), every file at --set graph.scale=full (rmp #211).
# Load (cap 256M): BulkImport, the digest check, the oracle figures check,
# then lookups by NIF and contract id before ("NifScan", "ContractScan")
# and after ("NifIndexLoad", "ContractIndexLoad") their Range index, and the key
# indexes the 2-hop reads start from.
# Rounds 1-3: memory.cap 5 %, 25 % and 100 % of the database files. Per
# round: EvictOsCache, "ColdPass" (every selected query once), Warm,
# "WarmPass" (each query task.repeat.count times, luceneutil's repetition),
# "Profiled" and "Explained" (each query once), and the indexed lookups.
# queries.tasks holds 10 categories; with tasks.per.category=10 the
# parameterless aggregations give 1 task each and TwoHop 10: 19 tasks, so
# a pass of 19 runs each task once.
#
# Metrics to read: per category (labels), the median of each task and the
# mean of the category (competition statistics); response time histograms;
# rows and rec/s; Profile's counters (rows, batches, entries read, buffer
# hits and misses, peak memory) and the Explain time against the execute
# time (phase split); the cache verdict and faults per cap (CacheSweep);
# heap per row; read_bytes (persistent storage only).
#
# Checks: PortalBaseOracle(digest) and PortalBaseOracle(figures) compare the
# load digest and every oracle figure with the rmp #109 report before any
# measured query (counts exactly, money as exact decimal text, the degree
# distribution and the three top-10 lists); every execution's result
# checksum must equal the earlier executions of the same query and
# parameters in every round (no write runs after the load).
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/portal-base/queries.alg
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/portal-base.alg calibrated its kinds of
# task.
# Calibrated kinds in this file: BulkImport, CreateIndex, LookupByIndex,
# QueryAll.
# Not calibrated: CacheSweep, EvictOsCache, Explain, PortalBaseOracle,
# Profile, Warm.
# Smallest input with a stable A/A cv (at most 5 % over 20 processes): a
# random-walk sample of 40 000 nodes and 215 539 edges of the dev set: the
# nine aggregations of queries.tasks cv 1.3 to 3.0 %, TwoHop 4.4 %, WCC
# 0.5 %, PageRank 0.7 %; batches of 100 indexed lookups by contract id 7.0 %
# (not stable by this rule). At 10 000 nodes WCC (1.0 %) and PageRank
# (0.8 %) are stable; the queries and lookups of that size all ended within
# warmup.sec (5 s) and have no figure. The dev set itself was not compared
# A/A (one aggregation takes 1 to 3 s there).
# Smallest repetition count: 3 kept runs give a cv within 0.5 points of the
# cv from 10 (task.repeat.count 13, warm.skip 3).

graph.source=portal-base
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
{ "NifScan" LookupByIndex(label=Entity, key=nif, sample=MATCH (e:Entity) WHERE e.nif IS NOT NULL RETURN e.nif AS nif ORDER BY nif LIMIT 1000) } : 50
{ "ContractScan" LookupByIndex(label=Contract, key=idcontrato) } : 50
CloseSession
{ "IndexNif" CreateIndex(range, node, Entity, nif) }
{ "IndexContract" CreateIndex(range, node, Contract, idcontrato) }
{ "IndexKey" CreateIndex(range, node, Entity, key) }
OpenSession
{ "NifIndexLoad" LookupByIndex(label=Entity, key=nif, sample=MATCH (e:Entity) WHERE e.nif IS NOT NULL RETURN e.nif AS nif ORDER BY nif LIMIT 1000) } : 2000
{ "ContractIndexLoad" LookupByIndex(label=Contract, key=idcontrato) } : 2000
CloseSession
CloseDatabase
SetProp(memory.cap, cap:5%:25%:100%)

{ "CapRounds"
    EvictOsCache
    OpenDatabase
    OpenSession
    { "ColdPass" QueryAll } : 19
    CloseSession
    Warm
    OpenSession
    { "WarmPass" QueryAll } : 380
    { "Profiled" Profile } : 19
    { "Explained" Explain } : 19
    { "NifIndex" LookupByIndex(label=Entity, key=nif, sample=MATCH (e:Entity) WHERE e.nif IS NOT NULL RETURN e.nif AS nif ORDER BY nif LIMIT 1000) } : 2000
    { "ContractIndex" LookupByIndex(label=Contract, key=idcontrato) } : 2000
    CloseSession
    CloseDatabase
    NewRound
} : 3

CacheSweep(ColdPass_19)
CacheSweep(WarmPass_380)
RepSumByNameRound
RepSumByName
