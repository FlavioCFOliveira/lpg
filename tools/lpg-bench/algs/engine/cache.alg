# engine/cache.alg - cache behaviour of scans, traversals and point reads (rmp #124, #192; TS-30 Suites).
#
# Purpose: when a read is disk-bound and would gain from more cache, when the
# buffer pool thrashes, and where more cache stops paying back (the knee of
# the miss-ratio curve), for three access patterns: a label scan, 2-hop
# expansions and point lookups through an index; each cold (OS cache dropped
# and pool emptied by EvictOsCache) and warm.
# Pattern: luceneutil cold runs (benchUtil.py runSimpleSearchBench, :1226)
# @ 0617f58, Apache-2.0; PostgreSQL pg_buffercache and pg_stat_io (hits and
# reads per context), studied in rmp #192.
#
# Load (round 1, cap 256M): the synthetic graph, the Range index on
# (:N {id}), then close. Rounds 1-3: memory.cap at 1 %, 10 % and 100 % of the
# database files' size, set by SetProp after the load (a percentage needs
# the files). Per round: EvictOsCache on the closed files, OpenDatabase at
# the round's cap (an empty pool), then "ScanCold", "ExpandCold",
# "PointCold"; Warm; then "ScanWarm", "ExpandWarm", "PointWarm".
#
# Metrics to read: the cache column (verdict and its rule) of every named
# task; the pool hit ratio, the OS-cache hit ratio, evictions per fault,
# dirty flushes per eviction and the unused-eviction share (cache
# diagnosis); fincore residency before and after (cache.residency); the
# CacheSweep tables: faults per operation against memory.cap and the knee;
# read_bytes (persistent storage only: on tmpfs every read is cached).
# Expected shape (rmp #124 AC): more page-cache faults at 1 % than at 10 %,
# and more at 10 % than at 100 %.
#
# Checks: the load digest of BulkImport; the result checksums of the scans,
# expansions and lookups, equal across the three rounds (no write runs after
# the load).
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/engine/cache.alg

graph.source=synthetic
synthetic.nodes=1000000
synthetic.edges=4000000
synthetic.types=4
synthetic.skew=1.0
batch.size=1000
memory.cap=256M
cache.residency=true
report.metrics=page_cache.hits,page_cache.page_faults,page_cache.evictions,page_cache.evicted_unused,page_cache.evicted_reused,page_cache.flushes,page_cache.accounted_bytes
log.step=0
task.max.depth.log=1

ResetSystemErase
CreateDatabase
BulkImport
CreateIndex(range, node, N, id)
CloseDatabase
SetProp(memory.cap, cap:1%:10%:100%)

{ "CapRounds"
    EvictOsCache
    OpenDatabase
    OpenSession
    { "ScanCold" ScanLabel(label=N) }
    { "ExpandCold" Expand(2, T0, out) } : 200
    { "PointCold" LookupByIndex(label=N, key=id) } : 2000
    CloseSession
    Warm
    OpenSession
    { "ScanWarm" ScanLabel(label=N) }
    { "ExpandWarm" Expand(2, T0, out) } : 200
    { "PointWarm" LookupByIndex(label=N, key=id) } : 2000
    CloseSession
    CloseDatabase
    NewRound
} : 3

CacheSweep(ScanCold)
CacheSweep(ExpandCold_200)
CacheSweep(PointCold_2000)
CacheSweep(ScanWarm)
CacheSweep(ExpandWarm_200)
CacheSweep(PointWarm_2000)
RepSumByNameRound
RepSumByName
