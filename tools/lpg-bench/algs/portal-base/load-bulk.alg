# portal-base/load-bulk.alg - bulk load of the Portal BASE graph (rmp #125; TS-30 Suites).
#
# Purpose: what lpg's bulk importer (ImportMode::FastLoad, one request) costs
# on the procurement graph, by memory cap: time, CPU, heap, spill files,
# fsyncs, bytes written, final space; then what the key indexes cost to
# build, and a cold and a warm full scan of the loaded graph.
# Pattern: Lucene conf/indexLineFile.alg (load a corpus, rounds of a setting)
# and luceneutil Indexer.java @ 3d903e3 / 0617f58, Apache-2.0.
#
# Data: graph.source=portal-base: at graph.scale=dev (default) the 2025
# contracts, announcements and modifications and the entities, at --set
# graph.scale=full every year, announcement and modification (persistent
# storage; rmp #211). Dataset and mapping: sprint 9 rmp #109
# (DECISION 99); the manifest and files come from its suite.
# Rounds 1-3: memory.cap 32M, 128M, 512M (32M is the full tier's floor for
# algorithms, rmp #109 DECISION 1262). Per round, on a fresh database:
# BulkImport ("Load"), the digest check, the Range indexes on the node keys
# ("Index"), CheckIntegrity ("Check"), then a cold and a warm Warm scan.
#
# Metrics to read: elapsedSec and rec/s (elements) of "Load" by round;
# store.spill_bytes, write_bytes, syncs, Storage operations by file kind
# (persistent storage only); heap peak and allocations per record; space
# after the load and after the indexes; the cache verdict of "ScanCold"
# and "ScanWarm"; the hot spots with --profile cpu or heap.
#
# Checks: the graph digest after loading (key "graph digest after loading
# <graph.source>") is equal in every round, and PortalBaseOracle(digest)
# compares it with the digest of the rmp #109 oracle report of the tier
# (AC: load digests equal the sprint 9 digests); CheckIntegrity.
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench run algs/portal-base/load-bulk.alg

graph.source=portal-base
batch.size=1000
memory.cap=cap:32M:128M:512M
report.metrics=store.spill_bytes,store.size.database,page_cache.page_faults,page_cache.evictions,page_cache.flushes,log.appended_bytes,index.range.populated
log.step=0
task.max.depth.log=1

{ "Rounds"
    ResetSystemErase
    CreateDatabase
    { "Load" BulkImport }
    PortalBaseOracle(digest)
    { "Index"
        CreateIndex(range, node, Contract, idcontrato)
        CreateIndex(range, node, Entity, key)
        CreateIndex(range, node, Procedure, idprocedimento)
        CreateIndex(range, node, CPV, code)
        CreateIndex(range, node, NUTS, code)
        CreateIndex(range, node, Location, name)
        CreateIndex(range, node, Announcement, idAnuncio)
        CreateIndex(range, node, Modification, key)
    }
    { "Check" CheckIntegrity }
    EvictOsCache
    { "ScanCold" Warm }
    { "ScanWarm" Warm }
    CloseDatabase
    NewRound
} : 3

RepSumByNameRound
RepSumByName
