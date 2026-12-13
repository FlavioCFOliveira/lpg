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
