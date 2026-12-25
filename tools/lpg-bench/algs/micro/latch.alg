# Micro-benchmarks of the buffer pool's latches (TS-30 Benchmark framework,
# micro layer; rmp #22, unverified point 5 of TS-30).
#
# Question: are std's latches fast enough for the pool (TS-08), or could
# another latch type reduce a page fetch? A pool hit takes two shared std
# latches, the page-table shard's and the frame's. latch.read is one of them
# alone. Twice latch.read, divided by pool.threads at the same number of
# threads, is the share of a hit that another latch could reduce.
# "same" is the worst case, one latch for every thread (a hot page or shard);
# "own" has no sharing. pool.threads spreads its fetches over the pages.
#
# The minimum pool size and the double caching of the same point are in
# pool.alg: pool.floor.*, and pool.miss.random.cached against .cold.
#
# Read in RepMicro: ns/op with its cv. The operations of all threads are
# counted, so ns/op at N threads is the elapsed time over N x batch.
#
# Not calibrated: this file has had no A/A run (rmp #22). Read the cv and n of
# every figure before drawing a conclusion from it.
warmup.sec=0
warm.skip=0

{ "latch.same.1" Micro(latch.read on:same threads:1 batch:10000000 warmup:2) } : 20
{ "latch.same.4" Micro(latch.read on:same threads:4 batch:2000000 warmup:2) } : 20
{ "latch.same.16" Micro(latch.read on:same threads:16 batch:500000 warmup:2) } : 20
{ "latch.own.4" Micro(latch.read on:own threads:4 batch:10000000 warmup:2) } : 20
{ "latch.own.16" Micro(latch.read on:own threads:16 batch:10000000 warmup:2) } : 20

{ "pool.threads.1" Micro(pool.threads threads:1 share:100 batch:1000000 warmup:2) } : 20
{ "pool.threads.4" Micro(pool.threads threads:4 share:100 batch:1000000 warmup:2) } : 20
{ "pool.threads.16" Micro(pool.threads threads:16 share:100 batch:1000000 warmup:2) } : 20

RepMicro
RepSumByName
