# portal-base/mixed.alg - reads in parallel with contract inserts at a fixed rate (rmp #125; TS-30 Suites).
#
# Purpose: what concurrent contract inserts, label changes and deletes cost
# the readers of the procurement graph (lookups by key, NIF and contract id,
# 2-hop reads, per-awardee sums), against the same reads alone.
# Pattern: Lucene conf/basicNRT.alg (add at a rate while searching) @
# 3d903e3 and luceneutil nrtPerf.py @ 0617f58, Apache-2.0.
#
# Data: portal-base: the 2025 files and the entities at graph.scale=dev
# (default), every file at --set graph.scale=full (rmp #211).
# Load: BulkImport, the digest check, the Range indexes the reads use.
# "QuietReads": 4 readers (QueryAll) for 30 s, alone.
# "MixedReads": the same readers for 30 s while, in the background,
#   "Inserts" add contract batches at 10/s (AddNodes: the next Contract
#   rows of the dataset's files, which repeat contracts already loaded),
#   "Flags" set and remove the label Flagged on contract batches at 5/s
#   (GD02), and "Deletes" detach-delete contract batches at 1/s (GD04),
#   contracts matched by idcontrato.
#
# Metrics to read: the response-time and service-time histograms of QueryAll
# in "QuietReads" against "MixedReads", per category (labels); rec/s; the
# writers' kept rate; transaction.rollbacks and failed commits; off-CPU
# share and voluntary context switches; the cache verdict.
#
# Checks: PortalBaseOracle(digest); the readers' result checksums, equal
# across threads and repetitions while no write commits (in "MixedReads" a
# read during which a write committed is not checked, and is counted,
# rmp #120); CheckIntegrity at the end.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/portal-base/mixed.alg
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/portal-base.alg calibrated its kinds of
# task.
# Calibrated kinds in this file: BulkImport, CreateIndex, QueryAll.
# Not calibrated: CheckIntegrity, DeleteElements, PortalBaseOracle,
# RemoveLabel, SetLabel.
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
batch.size=100
tx.size=100
source.forever=true
memory.cap=128M
tasks.file=mixed.tasks
tasks.sample.EntityByKey=MATCH (e:`Entity`) RETURN e.`key` AS key ORDER BY key LIMIT 2000
tasks.sample.EntityByNif=MATCH (e:`Entity`) WHERE e.`nif` IS NOT NULL RETURN e.`nif` AS nif ORDER BY nif LIMIT 2000
tasks.sample.ContractById=MATCH (c:`Contract`) RETURN c.`idcontrato` AS id ORDER BY id LIMIT 2000
tasks.sample.TwoHop=MATCH (e:`Entity`)-[:`CONTRACTS`]->(c:`Contract`) RETURN DISTINCT e.`key` AS key ORDER BY key LIMIT 2000
tasks.sample.ContractsOfAwardee=MATCH (c:`Contract`)-[:`AWARDED_TO`]->(e:`Entity`) RETURN DISTINCT e.`key` AS key ORDER BY key LIMIT 2000
tasks.per.category=20
task.repeat.count=20
report.metrics=transaction.committed,transaction.rollbacks,transaction.failed_commits,transaction.commit_latency,db.query.execution.latency.millis,page_cache.hits,page_cache.page_faults
log.step=0
task.max.depth.log=2

ResetSystemErase
CreateDatabase
BulkImport
PortalBaseOracle(digest)
CreateIndex(range, node, Entity, key)
CreateIndex(range, node, Entity, nif)
CreateIndex(range, node, Contract, idcontrato)
OpenSession

{ "QuietReads"
    [ "Readers" { QueryAll } : 30s ] : 4
}

{ "MixedReads"
    { "Inserts" AddNodes } : * : 10/sec &
    { "Flags" SetLabel(label=Flagged, key=idcontrato) RemoveLabel(label=Flagged, key=idcontrato) } : * : 5/sec &
    { "Deletes" DeleteElements(detach=true, key=idcontrato) } : * : 1/sec &
    [ "Readers" { QueryAll } : 30s ] : 4
}

CloseSession
CheckIntegrity
CloseDatabase

RepSumByName
RepSumByPref Readers
