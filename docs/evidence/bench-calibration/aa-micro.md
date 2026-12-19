# A/A precision: `micro`

Comparison `20261219T124521Z-compare-micro-666F2F0955587083` of `tools/lpg-bench/algs/calibration/micro.alg`, one build against itself, 20 process iterations per competitor (rmp #129). Metric `time_ns` (elapsed per run). Columns: the mean of the baseline's per-process medians in ms; the coefficient of variation (cv, %) of those medians for the baseline (b) and the candidate (c); the pct diff; *p* as lpg-bench computes it (normal, luceneutil `benchUtil.py:1528`) and *p* under Student's *t* with 2*n* − 2 degrees of freedom; whether *p* ≤ 0.05; the baseline cv recomputed from the first *k* kept runs of each process (k = 3, 5, 10, all; – where a process kept fewer runs, or the task ran on several threads); the timer probe and the counting allocator's overhead as a share of the task's median run (%).

**Share significant at p ≤ 0.05: 1 of 46 tested tasks (2.2 %); binomial 95 % bound for 46 tasks at 5 %: 5 (10.9 %); within the bound.** Under Student's t: 1 (2.2 %).

| Task | mean ms | cv b % | cv c % | pct | p | p (t) | sig | cv k3 | cv k5 | cv k10 | cv all | timer probe % | alloc probe % |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| category micro | 24.437 | 0.65 | 0.64 | -0.17 | 0.403 | 0.409 | no | – | – | – | – | – | – |
| Micro(btree.leaf_search nodes:10000 edges:100000 batch:200000 warmup:5) [micro: btree.leaf_search nodes:10000 edges:100000 batch:200000 warmup:5] | 64.062 | 0.79 | 0.76 | -0.39 | 0.107 | 0.116 | no | 0.76 | 0.80 | 0.78 | 0.79 | 0.000 | 0.000 |
| Micro(btree.leaf_search nodes:10000 edges:100000 batch:50000 warmup:5) [micro: btree.leaf_search nodes:10000 edges:100000 batch:50000 warmup:5] | 16.122 | 4.85 | 0.73 | -1.05 | 0.339 | 0.345 | no | 4.80 | 4.81 | 4.87 | 4.85 | 0.000 | 0.000 |
| Micro(gql.parse query:IS7 batch:1000 warmup:5) [micro: gql.parse query:IS7 batch:1000 warmup:5] | 20.729 | 0.84 | 0.99 | 0.09 | 0.758 | 0.760 | no | 1.05 | 1.02 | 0.89 | 0.84 | 0.000 | 2.631 |
| Micro(gql.parse query:IS7 batch:4000 warmup:5) [micro: gql.parse query:IS7 batch:4000 warmup:5] | 83.136 | 0.93 | 0.85 | 0.10 | 0.715 | 0.717 | no | 0.88 | 0.88 | 0.94 | 0.93 | 0.000 | 2.620 |
| Micro(gql.plan query:IS7 batch:2000 warmup:5) [micro: gql.plan query:IS7 batch:2000 warmup:5] | 26.168 | 0.74 | 1.06 | 0.07 | 0.812 | 0.813 | no | 0.85 | 0.78 | 0.79 | 0.74 | 0.000 | 7.540 |
| Micro(gql.plan query:IS7 batch:500 warmup:5) [micro: gql.plan query:IS7 batch:500 warmup:5] | 6.658 | 1.22 | 1.13 | 0.37 | 0.314 | 0.320 | no | 2.21 | 1.99 | 1.43 | 1.22 | 0.001 | 7.394 |
| Micro(mvcc.visible keys:10000 versions:8 at:1 batch:25000 warmup:5) [micro: mvcc.visible keys:10000 versions:8 at:1 batch:25000 warmup:5] | 35.739 | 1.48 | 3.50 | 0.19 | 0.827 | 0.829 | no | 1.47 | 1.47 | 1.45 | 1.48 | 0.000 | 3.733 |
| Micro(mvcc.visible keys:10000 versions:8 at:1 batch:6250 warmup:5) [micro: mvcc.visible keys:10000 versions:8 at:1 batch:6250 warmup:5] | 8.944 | 2.80 | 2.04 | -0.60 | 0.435 | 0.439 | no | 2.87 | 2.88 | 2.86 | 2.80 | 0.001 | 3.749 |
| Micro(obs.counter batch:1000000 warmup:5) [micro: obs.counter batch:1000000 warmup:5] | 7.407 | 1.57 | 0.66 | -0.67 | 0.078 | 0.087 | no | 1.56 | 1.56 | 1.64 | 1.57 | 0.001 | 0.000 |
| Micro(obs.counter batch:250000 warmup:5) [micro: obs.counter batch:250000 warmup:5] | 1.851 | 1.61 | 1.07 | -0.46 | 0.292 | 0.298 | no | 2.37 | 1.96 | 1.70 | 1.61 | 0.003 | 0.000 |
| Micro(pool.hit share:100 pages:16384 batch:100000 warmup:5) [micro: pool.hit share:100 pages:16384 batch:100000 warmup:5] | 5.819 | 1.02 | 1.43 | -0.42 | 0.280 | 0.286 | no | 1.04 | 1.66 | 1.61 | 1.02 | 0.001 | 0.000 |
| Micro(pool.hit share:100 pages:16384 batch:25000 warmup:5) [micro: pool.hit share:100 pages:16384 batch:25000 warmup:5] | 1.465 | 1.32 | 1.86 | 0.51 | 0.323 | 0.329 | no | 1.68 | 1.52 | 1.35 | 1.32 | 0.003 | 0.001 |
| Micro(pool.random dist:zipf share:10 pages:16384 batch:12500 warmup:5) [micro: pool.random dist:zipf share:10 pages:16384 batch:12500 warmup:5] | 19.579 | 0.94 | 1.29 | 0.43 | 0.227 | 0.235 | no | 1.10 | 0.98 | 0.98 | 0.94 | 0.000 | 0.000 |
| Micro(pool.random dist:zipf share:10 pages:16384 batch:50000 warmup:5) [micro: pool.random dist:zipf share:10 pages:16384 batch:50000 warmup:5] | 78.628 | 0.92 | 0.84 | -0.05 | 0.865 | 0.866 | no | 1.30 | 1.23 | 0.98 | 0.92 | 0.000 | 0.000 |
| Micro(spill.map limit:1073741824 batch:100000 warmup:2) [micro: spill.map limit:1073741824 batch:100000 warmup:2] | 51.292 | 1.43 | 1.96 | 0.19 | 0.721 | 0.723 | no | 1.68 | 1.59 | 1.52 | 1.43 | 0.000 | 1.582 |
| Micro(spill.map limit:1073741824 batch:25000 warmup:2) [micro: spill.map limit:1073741824 batch:25000 warmup:2] | 10.681 | 1.42 | 2.27 | 0.19 | 0.754 | 0.755 | no | 1.20 | 1.24 | 1.32 | 1.42 | 0.000 | 1.908 |
| Micro(value.decode props:8 batch:100000 warmup:5) [micro: value.decode props:8 batch:100000 warmup:5] | 42.409 | 1.66 | 1.12 | -0.81 | 0.069 | 0.077 | no | 1.34 | 0.73 | 0.86 | 1.66 | 0.000 | 6.291 |
| Micro(value.decode props:8 batch:25000 warmup:5) [micro: value.decode props:8 batch:25000 warmup:5] | 10.647 | 1.43 | 1.12 | -0.77 | 0.056 | 0.064 | no | 2.18 | 1.27 | 1.46 | 1.43 | 0.000 | 6.264 |
| Micro(value.encode props:8 batch:100000 warmup:5) [micro: value.encode props:8 batch:100000 warmup:5] | 33.567 | 2.29 | 1.60 | -0.89 | 0.155 | 0.163 | no | 3.28 | 2.92 | 2.55 | 2.29 | 0.000 | 12.573 |
| Micro(value.encode props:8 batch:25000 warmup:5) [micro: value.encode props:8 batch:25000 warmup:5] | 8.551 | 2.34 | 1.89 | -0.14 | 0.836 | 0.837 | no | 3.41 | 2.52 | 2.33 | 2.34 | 0.001 | 12.350 |
| Micro(wal.append batch:100000 warmup:5) [micro: wal.append batch:100000 warmup:5] | 3.317 | 0.82 | 0.66 | -0.21 | 0.374 | 0.380 | no | 1.27 | 1.03 | 1.16 | 0.82 | 0.002 | 0.010 |
| Micro(wal.append batch:25000 warmup:5) [micro: wal.append batch:25000 warmup:5] | 0.848 | 1.08 | 1.69 | -0.29 | 0.520 | 0.524 | no | 1.57 | 1.15 | 1.04 | 1.08 | 0.006 | 0.011 |
| Seq | 18457.709 | 0.50 | 0.54 | -0.10 | 0.548 | 0.552 | no | – | – | – | 0.50 | 0.000 | 2.282 |
| btree.leaf_search.q_20 | 1629.135 | 1.41 | 0.94 | 0.18 | 0.640 | 0.643 | no | – | – | – | 1.41 | 0.000 | 0.106 |
| btree.leaf_search_20 | 2814.228 | 0.67 | 0.74 | 0.14 | 0.522 | 0.526 | no | – | – | – | 0.67 | 0.000 | 0.061 |
| gql.parse.IS7.q_20 | 591.628 | 0.77 | 1.47 | 0.54 | 0.148 | 0.156 | no | – | – | – | 0.77 | 0.000 | 2.312 |
| gql.parse.IS7_20 | 2151.064 | 0.96 | 0.78 | 0.07 | 0.807 | 0.808 | no | – | – | – | 0.96 | 0.000 | 2.532 |
| gql.plan.IS7.q_20 | 237.611 | 1.62 | 1.63 | -0.08 | 0.875 | 0.876 | no | – | – | – | 1.62 | 0.000 | 5.200 |
| gql.plan.IS7_20 | 717.080 | 0.84 | 1.03 | 0.11 | 0.700 | 0.702 | no | – | – | – | 0.84 | 0.000 | 6.891 |
| mvcc.visible.q_20 | 807.616 | 1.26 | 0.91 | -0.02 | 0.962 | 0.962 | no | – | – | – | 1.26 | 0.000 | 1.569 |
| mvcc.visible_20 | 1471.224 | 0.95 | 2.08 | 0.18 | 0.720 | 0.722 | no | – | – | – | 0.95 | 0.000 | 2.568 |
| obs.counter.q_20 | 47.968 | 1.38 | 1.11 | -0.29 | 0.463 | 0.467 | no | – | – | – | 1.38 | 0.000 | 0.006 |
| obs.counter_20 | 187.248 | 1.44 | 0.71 | -0.56 | 0.119 | 0.127 | no | – | – | – | 1.44 | 0.000 | 0.002 |
| pool.hit.100.q_20 | 245.425 | 6.38 | 5.33 | -2.25 | 0.221 | 0.229 | no | – | – | – | 6.38 | 0.000 | 0.010 |
| pool.hit.100_20 | 330.365 | 4.08 | 4.16 | -0.34 | 0.792 | 0.793 | no | – | – | – | 4.08 | 0.000 | 0.007 |
| pool.random.zipf.10.q_20 | 669.099 | 1.90 | 1.50 | 0.00 | 0.999 | 0.999 | no | – | – | – | 1.90 | 0.000 | 0.002 |
| pool.random.zipf.10_20 | 2163.832 | 0.82 | 0.92 | -0.74 | 0.007 | 0.011 | yes | – | – | – | 0.82 | 0.000 | 0.001 |
| spill.map.memory.q_20 | 320.865 | 1.17 | 1.72 | -0.00 | 0.998 | 0.998 | no | – | – | – | 1.17 | 0.000 | 1.400 |
| spill.map.memory_20 | 1546.744 | 1.38 | 1.54 | 0.19 | 0.674 | 0.676 | no | – | – | – | 1.38 | 0.000 | 1.154 |
| value.decode.q_20 | 267.023 | 1.12 | 0.74 | -0.12 | 0.694 | 0.696 | no | – | – | – | 1.12 | 0.000 | 6.294 |
| value.decode_20 | 1064.066 | 1.24 | 0.71 | -0.25 | 0.436 | 0.441 | no | – | – | – | 1.24 | 0.000 | 6.283 |
| value.encode.q_20 | 222.455 | 2.93 | 2.24 | 0.33 | 0.685 | 0.688 | no | – | – | – | 2.93 | 0.000 | 11.864 |
| value.encode_20 | 857.830 | 2.37 | 1.73 | -1.10 | 0.092 | 0.100 | no | – | – | – | 2.37 | 0.000 | 12.368 |
| wal.append.q_20 | 24.149 | 0.87 | 0.94 | -0.03 | 0.917 | 0.918 | no | – | – | – | 0.87 | 0.000 | 0.025 |
| wal.append_20 | 86.028 | 0.89 | 0.62 | -0.31 | 0.202 | 0.210 | no | – | – | – | 0.89 | 0.000 | 0.014 |
