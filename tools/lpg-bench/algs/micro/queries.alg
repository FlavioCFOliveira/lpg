# The project's micro-workloads (NFR-PERF-002; rmp #53) as micro-benchmarks
# (TS-30 Benchmark framework, micro layer; rmp #122): the M-LAYOUT layout
# workloads L1-L5 on its generator's graph (200 nodes, 1 000 edges, Zipf
# 0.8) from the hub and from a node of out-degree 1, and the LDBC SNB
# Interactive short reads IS1-IS7 on a small SNB-shaped graph. Port of
# lpg's src/lab/micro.rs: every statement's rows are compared with the
# reference evaluation. Then projection, filter and LIMIT over a list of
# 10 000 rows (rmp #524), the operators that rmp #523 changes: the same file
# measures lpg before and after it.
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/micro.alg calibrated its kinds of task.
# Calibrated kinds in this file: none.
# Not calibrated: query.layout, query.layout_insert, query.snb_short,
# query.rows.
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

{ "rows.project" Micro(query.rows case:project batch:20 warmup:2) } : 20
{ "rows.filter" Micro(query.rows case:filter batch:20 warmup:2) } : 20
{ "rows.filter_project" Micro(query.rows case:filter_project batch:20 warmup:2) } : 20
{ "rows.limit" Micro(query.rows case:limit batch:200 warmup:2) } : 20
{ "rows.filter_limit" Micro(query.rows case:filter_limit batch:200 warmup:2) } : 20

RepMicro
RepSumByName
