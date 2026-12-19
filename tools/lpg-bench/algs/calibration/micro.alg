# calibration/micro.alg - A/A precision and sensitivity of the micro layer
# (rmp #129; TS-30 Benchmark framework, Calibration).
#
# Purpose: the representative subset of algs/micro/ that the calibration
# compares with itself over 20 process iterations and with a planted cost.
# The seven micro files take about 37 minutes per process together; this
# file keeps one benchmark of each component family: value encoding and
# decoding and MVCC visibility (codec.alg), the spill map (codec.alg), the
# observability counter (codec.alg), GQL parse and plan (gql.alg), buffer
# pool hits and random access (pool.alg), the B+tree leaf search
# (btree.alg, on a graph of 10^4 nodes and 10^5 edges instead of
# 10^6 and 10^7, which only shortens its untimed preparation) and the WAL
# append (wal.alg).
#
# Inputs: each benchmark at two batch sizes, B/4 (suffix .q) and B (the
# operations of one run, the size its micro file uses or less), so that the
# A/A coefficient of variation can be read at two run lengths (minimal
# stable input). Micro parameters are literal values (Micro layer), so the
# two sizes are two named sequences, not rounds.
# Repetitions: 20 measured runs after each benchmark's own warmup batches,
# as the micro files (warmup.sec and warm.skip are off: Micro layer).
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench compare --baseline . algs/calibration/micro.alg

warmup.sec=0
warm.skip=0

{ "value.encode.q" Micro(value.encode props:8 batch:25000 warmup:5) } : 20
{ "value.encode" Micro(value.encode props:8 batch:100000 warmup:5) } : 20
{ "value.decode.q" Micro(value.decode props:8 batch:25000 warmup:5) } : 20
{ "value.decode" Micro(value.decode props:8 batch:100000 warmup:5) } : 20
{ "mvcc.visible.q" Micro(mvcc.visible keys:10000 versions:8 at:1 batch:6250 warmup:5) } : 20
{ "mvcc.visible" Micro(mvcc.visible keys:10000 versions:8 at:1 batch:25000 warmup:5) } : 20
{ "spill.map.memory.q" Micro(spill.map limit:1073741824 batch:25000 warmup:2) } : 20
{ "spill.map.memory" Micro(spill.map limit:1073741824 batch:100000 warmup:2) } : 20
{ "obs.counter.q" Micro(obs.counter batch:250000 warmup:5) } : 20
{ "obs.counter" Micro(obs.counter batch:1000000 warmup:5) } : 20
{ "gql.parse.IS7.q" Micro(gql.parse query:IS7 batch:1000 warmup:5) } : 20
{ "gql.parse.IS7" Micro(gql.parse query:IS7 batch:4000 warmup:5) } : 20
{ "gql.plan.IS7.q" Micro(gql.plan query:IS7 batch:500 warmup:5) } : 20
{ "gql.plan.IS7" Micro(gql.plan query:IS7 batch:2000 warmup:5) } : 20
{ "pool.hit.100.q" Micro(pool.hit share:100 pages:16384 batch:25000 warmup:5) } : 20
{ "pool.hit.100" Micro(pool.hit share:100 pages:16384 batch:100000 warmup:5) } : 20
{ "pool.random.zipf.10.q" Micro(pool.random dist:zipf share:10 pages:16384 batch:12500 warmup:5) } : 20
{ "pool.random.zipf.10" Micro(pool.random dist:zipf share:10 pages:16384 batch:50000 warmup:5) } : 20
{ "btree.leaf_search.q" Micro(btree.leaf_search nodes:10000 edges:100000 batch:50000 warmup:5) } : 20
{ "btree.leaf_search" Micro(btree.leaf_search nodes:10000 edges:100000 batch:200000 warmup:5) } : 20
{ "wal.append.q" Micro(wal.append batch:25000 warmup:5) } : 20
{ "wal.append" Micro(wal.append batch:100000 warmup:5) } : 20

RepMicro
