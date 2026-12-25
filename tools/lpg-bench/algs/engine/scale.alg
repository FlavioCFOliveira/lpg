# engine/scale.alg - bulk load and reads at 10^8 edges (rmp #22; TS-30 Suites).
#
# Purpose: whether lpg's own bulk load and reads keep their rate from 10^7 to
# 10^8 edges, where M-LAYOUT had one bulk load of two layouts only, on a
# prototype. Unverified point 13 of TS-30; cache.alg covers the reads at
# several caps on a smaller graph.
# Pattern: Lucene conf/indexing.alg (rounds of a size) @ 3d903e3, Apache-2.0.
#
# Rounds 1-2: 10^6 nodes and 10^7 edges, then 10^7 nodes and 10^8 edges, on a
# fresh database, memory.cap 1G. Per round: BulkImport, the index on
# (:N {id}), then from cold files 20 000 one-hop expansions and 20 000
# lookups from random nodes.
#
# Limits: nodes and edges of the synthetic source carry few properties; one
# host. The digest of a load exports the whole graph after the measured
# window: it adds to the duration of the run, not to the figures.
#
# Metrics to read: rec/s, CPU, read_bytes and write_bytes of BulkImport;
# store.size.database per element; page faults per operation and rec/s of the
# cold reads; peak RSS.
#
# Checks: the load digest of BulkImport.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/engine/scale.alg
#
# Not calibrated: this file has had no A/A run (rmp #22). Read the cv and n of
# every figure before drawing a conclusion from it.

graph.source=synthetic
# Round 0 only draws the start nodes: a sequence measures the draw, a scan of
# every node, in its first round (rmp #22). Read rounds 1 and 2.
synthetic.nodes=n:1000000:1000000:10000000
synthetic.edges=e:10000000:10000000:100000000
synthetic.types=4
synthetic.skew=1.0
batch.size=1000
memory.cap=1G
report.metrics=page_cache.hits,page_cache.page_faults,page_cache.evictions,store.size.database
log.step=0
task.max.depth.log=1

{ "Rounds"
    ResetSystemErase
    CreateDatabase
    BulkImport
    CreateIndex(range, node, N, id)
    CloseDatabase
    EvictOsCache
    OpenDatabase
    OpenSession
    { "ExpandCold" Expand(1, T0, out, sample=MATCH (n:N) RETURN n.id LIMIT 1000000) > : 20000
    { "PointCold" LookupByIndex(label=N, key=id, sample=MATCH (n:N) RETURN n.id LIMIT 1000000) > : 20000
    CloseSession
    CloseDatabase
    NewRound
} : 3

RepSumByNameRound
RepSumByName
