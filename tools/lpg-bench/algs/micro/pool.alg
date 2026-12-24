# Micro-benchmarks of the buffer pool (TS-30 Benchmark framework, micro
# layer; rmp #122). Port of lpg's laboratory workload src/lab/pool.rs (task
# #13): one database of 131 072 tagged pages (1 GiB); one operation is one
# fetch (pin, shared latch, read of the page's first word, unpin), checked
# against the page number.
#
# Read in RepMicro: ns/op, allocs/op; in RepSumByName: page_cache.hits,
# page_cache.page_faults, page_cache.evictions, page_cache.evicted_unused.
# The os:cold and os:cached rows (the laboratory's double-caching run) are
# valid only with LPG_BENCH_WORK_DIR on persistent storage.
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/micro.alg calibrated its kinds of task.
# Calibrated kinds in this file: pool.hit, pool.random.
# Not calibrated: pool.cleaner, pool.evict, pool.floor, pool.miss,
# pool.threads.
# Smallest input with a stable A/A cv (at most 5 % over 20 processes): every
# calibrated benchmark is stable at the smaller of its two calibrated
# batches, a quarter of its micro file's batch or less: cv 0.8 to 4.9 %
# (btree.leaf_search at batch 50 000 the highest), and 0.7 to 2.3 % at the
# larger batch. The pool benchmarks ran over 16 384 pages instead of 131 072
# and btree.leaf_search on a graph of 10^4 nodes instead of 10^6.
# Smallest repetition count: 3 measured runs give a cv within 1.1 points of
# the cv from 20 for every calibrated benchmark; the micro files keep 20 (10
# for the slow ones) after their own warmup batches.
warmup.sec=0
warm.skip=0

{ "pool.hit.100" Micro(pool.hit share:100 batch:100000 warmup:5) } : 20
{ "pool.hit.10" Micro(pool.hit share:10 batch:100000 warmup:5) } : 20
{ "pool.hit.1" Micro(pool.hit share:1 batch:100000 warmup:5) } : 20

{ "pool.miss.10" Micro(pool.miss share:10 batch:20000 warmup:2) } : 20
{ "pool.miss.1" Micro(pool.miss share:1 batch:20000 warmup:2) } : 20
{ "pool.miss.random.cached" Micro(pool.miss share:10 order:random os:cached batch:10000 warmup:1) } : 10
{ "pool.miss.random.cold" Micro(pool.miss share:10 order:random os:cold batch:10000 warmup:1) } : 10
{ "pool.evict.10" Micro(pool.evict share:10 batch:20000 warmup:2) } : 20

{ "pool.random.uniform.100" Micro(pool.random dist:uniform share:100 batch:50000 warmup:5) } : 20
{ "pool.random.zipf.10" Micro(pool.random dist:zipf share:10 batch:50000 warmup:5) } : 20
{ "pool.random.uniform.1" Micro(pool.random dist:uniform share:1 batch:50000 warmup:5) } : 20

{ "pool.cleaner.10" Micro(pool.cleaner share:10) } : 20

{ "pool.floor.alone" Micro(pool.floor permille:10 competing:false batch:50000 warmup:2) } : 10
{ "pool.floor.5" Micro(pool.floor permille:5 competing:true batch:50000 warmup:2) } : 10
{ "pool.floor.10" Micro(pool.floor permille:10 competing:true batch:50000 warmup:2) } : 10
{ "pool.floor.20" Micro(pool.floor permille:20 competing:true batch:50000 warmup:2) } : 10
{ "pool.floor.50" Micro(pool.floor permille:50 competing:true batch:50000 warmup:2) } : 10

{ "pool.threads.1" Micro(pool.threads threads:1 share:100 batch:100000 warmup:2) } : 10
{ "pool.threads.4" Micro(pool.threads threads:4 share:100 batch:100000 warmup:2) } : 10
{ "pool.threads.8" Micro(pool.threads threads:8 share:100 batch:100000 warmup:2) } : 10
{ "pool.threads.16" Micro(pool.threads threads:16 share:100 batch:100000 warmup:2) } : 10
{ "pool.threads.16.10" Micro(pool.threads threads:16 share:10 batch:100000 warmup:2) } : 10

RepMicro
RepSumByName
