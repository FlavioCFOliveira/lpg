# The project's micro-workloads (NFR-PERF-002; rmp #53) as micro-benchmarks
# (TS-30 Benchmark framework, micro layer; rmp #122): the M-LAYOUT layout
# workloads L1-L5 on its generator's graph (200 nodes, 1 000 edges, Zipf
# 0.8) from the hub and from a node of out-degree 1, and the LDBC SNB
# Interactive short reads IS1-IS7 on a small SNB-shaped graph. Port of
# lpg's src/lab/micro.rs: every statement's rows are compared with the
# reference evaluation.
warmup.sec=0
warm.skip=0

{ "L1.hub" Micro(query.layout case:L1 start:hub batch:1000 warmup:2) } : 20
{ "L2.hub" Micro(query.layout case:L2 start:hub batch:1000 warmup:2) } : 20
{ "L3.hub" Micro(query.layout case:L3 start:hub batch:200 warmup:2) } : 20
{ "L4.hub" Micro(query.layout case:L4 start:hub batch:50 warmup:2) } : 20
{ "L1.low" Micro(query.layout case:L1 start:low batch:1000 warmup:2) } : 20
{ "L2.low" Micro(query.layout case:L2 start:low batch:1000 warmup:2) } : 20
{ "L3.low" Micro(query.layout case:L3 start:low batch:1000 warmup:2) } : 20
{ "L4.low" Micro(query.layout case:L4 start:low batch:1000 warmup:2) } : 20
{ "L5" Micro(query.layout_insert batch:100 warmup:1) } : 20

{ "IS1" Micro(query.snb_short case:IS1 batch:1000 warmup:2) } : 20
{ "IS2" Micro(query.snb_short case:IS2 batch:1000 warmup:2) } : 20
{ "IS3" Micro(query.snb_short case:IS3 batch:1000 warmup:2) } : 20
{ "IS4" Micro(query.snb_short case:IS4 batch:1000 warmup:2) } : 20
{ "IS5" Micro(query.snb_short case:IS5 batch:1000 warmup:2) } : 20
{ "IS6" Micro(query.snb_short case:IS6 batch:1000 warmup:2) } : 20
{ "IS7" Micro(query.snb_short case:IS7 batch:1000 warmup:2) } : 20

RepMicro
RepSumByName
