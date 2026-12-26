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
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/micro.alg calibrated its kinds of task.
# Calibrated kinds in this file: btree.leaf_search.
# Not calibrated: btree.build, btree.insert, btree.leaf_decode,
# btree.leaf_encode, btree.scan, btree.seek.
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

{ "btree.build" Micro(btree.build batch:50000 warmup:2) } : 20

{ "btree.seek.zipf.100" Micro(btree.seek dist:zipf share:100 batch:20000 warmup:5) } : 20
{ "btree.seek.uniform.100" Micro(btree.seek dist:uniform share:100 batch:20000 warmup:5) } : 20
{ "btree.seek.uniform.10" Micro(btree.seek dist:uniform share:10 batch:20000 warmup:5) } : 20
{ "btree.seek.uniform.1" Micro(btree.seek dist:uniform share:1 batch:20000 warmup:5) } : 20
{ "btree.seek.uniform.10.cold" Micro(btree.seek dist:uniform share:10 os:cold batch:2000 warmup:1) } : 20

{ "btree.scan.zipf.100" Micro(btree.scan dist:zipf share:100 batch:10000 warmup:5) } : 20
{ "btree.scan.uniform.10" Micro(btree.scan dist:uniform share:10 batch:10000 warmup:5) } : 20

# Every direction of a node and an edge type, over directed, undirected and
# mixed edges with the same endpoints (rmp #599). Not calibrated.
{ "btree.adjacency.directed" Micro(btree.adjacency mix:directed dist:zipf share:100 batch:10000 warmup:5) } : 20
{ "btree.adjacency.undirected" Micro(btree.adjacency mix:undirected dist:zipf share:100 batch:10000 warmup:5) } : 20
{ "btree.adjacency.mixed" Micro(btree.adjacency mix:mixed dist:zipf share:100 batch:10000 warmup:5) } : 20

{ "btree.insert.zipf.100" Micro(btree.insert dist:zipf share:100 batch:5000 warmup:2) } : 20
{ "btree.insert.uniform.10" Micro(btree.insert dist:uniform share:10 batch:5000 warmup:2) } : 20

{ "btree.leaf_search" Micro(btree.leaf_search batch:200000 warmup:5) } : 20
{ "btree.leaf_decode" Micro(btree.leaf_decode batch:2000 warmup:5) } : 20
{ "btree.leaf_encode" Micro(btree.leaf_encode batch:2000 warmup:5) } : 20

RepMicro
RepSumByName
