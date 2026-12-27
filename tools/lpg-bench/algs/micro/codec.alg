# Micro-benchmarks of value encoding, MVCC visibility, the spilling
# structures, the external sort, the bulk build and the metrics sink path
# (TS-30 Benchmark framework, micro layer; rmp #122). sort.external and
# bulk.build port the two phases of lpg's laboratory workload
# src/lab/bulk.rs (task #17); obs.counter ports src/lab/obs.rs.
#
# Read in RepMicro: ns/op, allocs/op and bytes/op. spill.* and sort.* with
# a small budget write spill files: their I/O columns are valid only with
# LPG_BENCH_WORK_DIR on persistent storage.
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/micro.alg calibrated its kinds of task.
# Calibrated kinds in this file: mvcc.visible, obs.counter, spill.map,
# value.decode, value.encode.
# Not calibrated: bulk.build, sort.external, spill.spool, value.key.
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

{ "value.encode" Micro(value.encode props:8 batch:100000 warmup:5) } : 20
{ "value.decode" Micro(value.decode props:8 batch:100000 warmup:5) } : 20
{ "value.key" Micro(value.key props:8 batch:200000 warmup:5) } : 20

# The numeric types beside INT64 and FLOAT64 (rmp #599). Not calibrated.
{ "value.encode.int256" Micro(value.encode kind:int256 batch:20000 warmup:5) } : 20
{ "value.encode.decimal" Micro(value.encode kind:decimal batch:20000 warmup:5) } : 20
{ "value.encode.float128" Micro(value.encode kind:float128 batch:20000 warmup:5) } : 20
{ "value.encode.float256" Micro(value.encode kind:float256 batch:20000 warmup:5) } : 20
{ "value.decode.int256" Micro(value.decode kind:int256 batch:20000 warmup:5) } : 20
{ "value.decode.decimal" Micro(value.decode kind:decimal batch:20000 warmup:5) } : 20
{ "value.decode.float128" Micro(value.decode kind:float128 batch:20000 warmup:5) } : 20
{ "value.decode.float256" Micro(value.decode kind:float256 batch:20000 warmup:5) } : 20
{ "value.key.int256" Micro(value.key kind:int256 batch:200000 warmup:5) } : 20
{ "value.key.decimal" Micro(value.key kind:decimal batch:200000 warmup:5) } : 20
{ "value.key.float128" Micro(value.key kind:float128 batch:200000 warmup:5) } : 20
{ "value.key.float256" Micro(value.key kind:float256 batch:200000 warmup:5) } : 20

{ "mvcc.visible.newest" Micro(mvcc.visible keys:10000 versions:8 at:8 batch:50000 warmup:5) } : 20
{ "mvcc.visible.oldest" Micro(mvcc.visible keys:10000 versions:8 at:1 batch:50000 warmup:5) } : 20

{ "spill.spool.memory" Micro(spill.spool record:100 limit:1073741824 batch:100000 warmup:2) } : 20
{ "spill.spool.file" Micro(spill.spool record:100 limit:1048576 batch:100000 warmup:2) } : 20
{ "spill.map.memory" Micro(spill.map limit:1073741824 batch:100000 warmup:2) } : 20
{ "spill.map.file" Micro(spill.map limit:1048576 batch:100000 warmup:2) } : 20

{ "sort.external.memory" Micro(sort.external memory_mib:256 batch:1000000 warmup:1) } : 10
{ "sort.external.runs" Micro(sort.external memory_mib:4 batch:1000000 warmup:1) } : 10
{ "bulk.build" Micro(bulk.build memory_mib:64 batch:1000000 warmup:1) } : 10

{ "obs.counter" Micro(obs.counter batch:1000000 warmup:5) } : 20

RepMicro
RepSumByName
