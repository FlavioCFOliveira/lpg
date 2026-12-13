# Micro-benchmarks of value encoding, MVCC visibility, the spilling
# structures, the external sort, the bulk build and the metrics sink path
# (TS-30 Benchmark framework, micro layer; rmp #122). sort.external and
# bulk.build port the two phases of lpg's laboratory workload
# src/lab/bulk.rs (task #17); obs.counter ports src/lab/obs.rs.
#
# Read in RepMicro: ns/op, allocs/op and bytes/op. spill.* and sort.* with
# a small budget write spill files: their I/O columns are valid only with
# LPG_BENCH_WORK_DIR on persistent storage.
warmup.sec=0
warm.skip=0

{ "value.encode" Micro(value.encode props:8 batch:100000 warmup:5) } : 20
{ "value.decode" Micro(value.decode props:8 batch:100000 warmup:5) } : 20
{ "value.key" Micro(value.key props:8 batch:200000 warmup:5) } : 20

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
