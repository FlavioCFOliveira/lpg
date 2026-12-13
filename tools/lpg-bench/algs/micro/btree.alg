# Micro-benchmarks of the B+tree (TS-30 Benchmark framework, micro layer;
# rmp #122). Port of lpg's laboratory workload src/lab/btree.rs (task #14):
# M-LAYOUT's graph of 10^6 nodes and 10^7 edges (2 x 10^7 adjacency keys),
# Zipf 0.8 and uniform endpoints, pools of 100 %, 10 % and 1 % of the data
# pages, the OS cache warm or evicted before each batch (os:cold).
#
# Read in RepMicro: ns/op with its sd, cv and n, allocs/op and bytes/op, the
# probe cost share; in RepSumByName: the I/O and lpg metric columns
# (page_cache.hits, page_cache.page_faults, page_cache.evictions).
# os:cold figures are valid only with LPG_BENCH_WORK_DIR on persistent
# storage. Each task builds its own database in prepare (untimed).
#
# Warmup runs inside each task (warmup:N batches, JMH @Warmup), so the
# competition runner's time warmup and warm.skip are off.
warmup.sec=0
warm.skip=0

{ "btree.build" Micro(btree.build batch:50000 warmup:2) } : 20

{ "btree.seek.zipf.100" Micro(btree.seek dist:zipf share:100 batch:20000 warmup:5) } : 20
{ "btree.seek.uniform.100" Micro(btree.seek dist:uniform share:100 batch:20000 warmup:5) } : 20
{ "btree.seek.uniform.10" Micro(btree.seek dist:uniform share:10 batch:20000 warmup:5) } : 20
{ "btree.seek.uniform.1" Micro(btree.seek dist:uniform share:1 batch:20000 warmup:5) } : 20
{ "btree.seek.uniform.10.cold" Micro(btree.seek dist:uniform share:10 os:cold batch:2000 warmup:1) } : 20

{ "btree.scan.zipf.100" Micro(btree.scan dist:zipf share:100 batch:10000 warmup:5) } : 20
{ "btree.scan.uniform.10" Micro(btree.scan dist:uniform share:10 batch:10000 warmup:5) } : 20

{ "btree.insert.zipf.100" Micro(btree.insert dist:zipf share:100 batch:5000 warmup:2) } : 20
{ "btree.insert.uniform.10" Micro(btree.insert dist:uniform share:10 batch:5000 warmup:2) } : 20

{ "btree.leaf_search" Micro(btree.leaf_search batch:200000 warmup:5) } : 20
{ "btree.leaf_decode" Micro(btree.leaf_decode batch:2000 warmup:5) } : 20
{ "btree.leaf_encode" Micro(btree.leaf_encode batch:2000 warmup:5) } : 20

RepMicro
RepSumByName
