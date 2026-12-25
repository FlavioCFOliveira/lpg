# engine/cache.alg - cache behaviour of scans, traversals and point reads (rmp #124, #192; TS-30 Suites).
#
# Purpose: when a read is disk-bound and would gain from more cache, when the
# buffer pool thrashes, and where more cache stops paying back (the knee of
# the miss-ratio curve), for three access patterns: a label scan, one-hop
# expansions and point lookups through an index; each cold (OS cache dropped
# and pool emptied by EvictOsCache) and warm.
# Pattern: luceneutil cold runs (benchUtil.py runSimpleSearchBench, :1226)
# @ 0617f58, Apache-2.0; PostgreSQL pg_buffercache and pg_stat_io (hits and
# reads per context), studied in rmp #192.
#
# Load (round 1, cap 256M): the synthetic graph, the Range index on
# (:N {id}), then close. Round 0 is discarded; rounds 1-3: memory.cap at
# 1 %, 10 % and 100 % of the
# database files' size, set by SetProp after the load (a percentage needs
# the files). Per round: EvictOsCache on the closed files, OpenDatabase at
# the round's cap (an empty pool), then "ScanCold", "ExpandCold",
# "PointCold"; Warm; then "ScanWarm", "ExpandWarm", "PointWarm".
#
# Working sets (rmp #124 FINDING, long-run step 2): the label scan reads
# about 700 pages (5.5 MiB) of the 336 MiB database, and the expansions and
# lookups started from the default sample, the first 1 000 keys (`LIMIT
# 1000`): every cold read fitted the 10 % cap, so the caps did not order
# their faults. The expansions and lookups therefore draw their start keys
# from every node (sample=, the 10^6 keys) and repeat 20 000 times: the
# one-hop expansions read the adjacency of random nodes across the
# database (about 100 MB read from disk per cold pass, more than the 10 %
# cap and less than the 100 % cap), and the lookups read random index
# leaves. Each pattern is one measured sequence of 20 000 operations (`>`:
# no statistics per operation, no residency probe per operation). One hop,
# not two: from random starts the second hop lands on the Zipf hubs, whose
# adjacency dominated the run time and varied between rounds. The label
# scan stays one pass: a pass over distinct pages faults each page once
# whatever the cap, so it cannot order the caps; it is kept for its
# disk-bound and cached verdicts.
#
# Metrics to read: the cache column (verdict and its rule) of every named
# task; the pool hit ratio, the OS-cache hit ratio, evictions per fault,
# dirty flushes per eviction and the unused-eviction share (cache
# diagnosis); fincore residency before and after the scans
# (cache.residency); the CacheSweep tables: faults per operation against
# memory.cap and the knee; read_bytes (persistent storage only: on tmpfs
# every read is cached).
# Expected shape (rmp #124 AC): more page-cache faults at 1 % than at 10 %,
# and more at 10 % than at 100 %, for the cold reads whose working set
# exceeds the 10 % cap: ExpandCold_20000 and PointCold_20000.
#
# Checks: the load digest of BulkImport; the result checksums of the scans,
# expansions and lookups, equal across the three rounds (no write runs after
# the load).
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/engine/cache.alg
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/engine.alg calibrated its kinds of task.
# Calibrated kinds in this file: BulkImport, CreateIndex, Expand,
# LookupByIndex, ScanLabel.
# Not calibrated: CacheSweep, EvictOsCache, Warm.
# Smallest input with a stable A/A cv (at most 5 % over 20 processes):
# synthetic graphs of 20 000 nodes and 80 000 edges (the smaller of the two
# calibrated sizes, 20 000 and 80 000 nodes) for ScanLabel (cv 1.3 %),
# AddNodes with tx.size 100 (2.3 %), Checkpoint (1.3 %), GraphDigest
# (1.2 %), BulkImport (3.4 %) and 2-hop Expand in batches of 100 (3.2 %;
# 6.3 % at 80 000 nodes). Batches of 100 indexed lookups (LookupByIndex)
# stay at 5.7 % at both sizes: not stable by this rule.
# Smallest repetition count: 13 runs per measured task (warm.skip 3 + 10
# kept): the cv from 10 kept runs is within 0.9 points of the cv from 20 for
# every calibrated task; 3 kept runs suffice except for Checkpoint (5.5 % at
# 20 000 nodes).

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
# Round 0 only draws the start nodes: a sequence measures the draw, a scan of
# every node, in its first round (rmp #22). Read rounds 1 to 3.
SetProp(memory.cap, cap:100%:1%:10%:100%)

{ "CapRounds"
    EvictOsCache
    OpenDatabase
    OpenSession
    { "ScanCold" ScanLabel(label=N) }
    { "ExpandCold" Expand(1, T0, out, sample=MATCH (n:N) RETURN n.id) > : 20000
    { "PointCold" LookupByIndex(label=N, key=id, sample=MATCH (n:N) RETURN n.id) > : 20000
    CloseSession
    Warm
    OpenSession
    { "ScanWarm" ScanLabel(label=N) }
    { "ExpandWarm" Expand(1, T0, out, sample=MATCH (n:N) RETURN n.id) > : 20000
    { "PointWarm" LookupByIndex(label=N, key=id, sample=MATCH (n:N) RETURN n.id) > : 20000
    CloseSession
    CloseDatabase
    NewRound
} : 4

CacheSweep(ScanCold)
CacheSweep(ExpandCold_20000)
CacheSweep(PointCold_20000)
CacheSweep(ScanWarm)
CacheSweep(ExpandWarm_20000)
CacheSweep(PointWarm_20000)
RepSumByNameRound
RepSumByName
