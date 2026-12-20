# Micro-benchmarks of the GQL front end (TS-30 Benchmark framework, micro
# layer; rmp #122): parse, bind and plan as separate steps, on the LDBC SNB
# short reads of queries.alg. gql.bind and gql.plan run inside one
# CALL micro.gql(batch) statement per run; gql.call measures that statement
# alone, to subtract.
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/micro.alg calibrated its kinds of task.
# Calibrated kinds in this file: gql.parse, gql.plan.
# Not calibrated: gql.bind, gql.call.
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

{ "gql.parse.IS1" Micro(gql.parse query:IS1 batch:20000 warmup:5) } : 20
{ "gql.parse.IS7" Micro(gql.parse query:IS7 batch:20000 warmup:5) } : 20
{ "gql.bind.IS7" Micro(gql.bind query:IS7 batch:10000 warmup:5) } : 20
{ "gql.plan.IS7" Micro(gql.plan query:IS7 batch:10000 warmup:5) } : 20
{ "gql.call" Micro(gql.call query:IS7 warmup:20) } : 100

RepMicro
RepSumByName
