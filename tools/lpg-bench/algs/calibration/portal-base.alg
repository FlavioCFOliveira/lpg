# calibration/portal-base.alg - A/A precision and sensitivity of the
# Portal BASE suite (rmp #129; TS-30 Benchmark framework, Calibration).
#
# Purpose: the representative subset of algs/portal-base/ that the
# calibration compares with itself over 20 process iterations and with a
# planted cost. One process of queries.alg alone takes about 19 minutes on
# the dev set (each aggregation 1 to 3 s), so the suite cannot run 20
# iterations within the calibration's 8-hour budget; this file keeps the
# suite's kinds of work on random-walk subgraph samples of the dev set
# (Feeds, Subgraph samples): the BulkImport, the nine aggregations and the
# 2-hop query of queries.tasks (queries.alg), indexed lookups by contract
# id (queries.alg), and WCC and PageRank on the entity-contract graph
# (algorithms.alg). The oracle checks of the suite need the whole data set
# and are not run on a sample; every query and lookup records its result
# checksum or row count, and the load its graph digest.
#
# Rounds 1-2 ("Size"): samples of 10 000 nodes (45 722 edges) and 40 000
# nodes (215 539 edges), one walk, so the smaller is nested in the larger, so that the A/A coefficient of
# variation can be read at two input sizes (minimal stable input).
# Repetitions: task.repeat.count 13 per drawn query (warm.skip 3 + 10):
# 11 queries (one per aggregation, two 2-hop keys), so QueryAll runs 143
# times; 23 runs of the other measured tasks.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench compare --baseline . algs/calibration/portal-base.alg

graph.source=portal-base:dev:subgraph(n=psize)
psize=n:10000:40000
batch.size=1000
memory.cap=256M
tasks.file=../portal-base/queries.tasks
tasks.sample.TwoHop=MATCH (e:`Entity`)-[:`CONTRACTS`]->(c:`Contract`) RETURN DISTINCT e.`key` AS key ORDER BY key LIMIT 200
tasks.per.category=2
task.repeat.count=13
log.step=0
task.max.depth.log=1

{ "Size"
    ResetSystemErase
    CreateDatabase
    BulkImport
    CreateIndex(range, node, Contract, idcontrato)
    OpenSession
    { "Queries" QueryAll } : 143
    { "LookupRep" { "Lookup100" LookupByIndex(label=Contract, key=idcontrato) > : 100 } : 23
    { "WCC" Algorithm(083, relationshipTypes=CONTRACTS, orientation=UNDIRECTED) } : 23
    { "PageRank" Algorithm(042, relationshipTypes=CONTRACTS, dampingFactor=0.85, maxIterations=20, tolerance=0.0000001) } : 23
    CloseSession
    CloseDatabase
    NewRound
} : 2

RepSumByNameRound
