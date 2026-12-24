# A/A precision: `engine`

Comparison `20261219T123925Z-compare-engine-4714F4872EDB1443` of `tools/lpg-bench/algs/calibration/engine.alg`, one build against itself, 20 process iterations per competitor (rmp #129). Metric `time_ns` (elapsed per run). Columns: the mean of the baseline's per-process medians in ms; the coefficient of variation (cv, %) of those medians for the baseline (b) and the candidate (c); the pct diff; *p* as lpg-bench computes it (normal, luceneutil `benchUtil.py:1528`) and *p* under Student's *t* with 2*n* − 2 degrees of freedom; whether *p* ≤ 0.05; the baseline cv recomputed from the first *k* kept runs of each process (k = 3, 5, 10, all; – where a process kept fewer runs, or the task ran on several threads); the timer probe and the counting allocator's overhead as a share of the task's median run (%).

**Share significant at p ≤ 0.05: 3 of 39 tested tasks (7.7 %); binomial 95 % bound for 39 tasks at 5 %: 4 (10.3 %); within the bound.** Under Student's t: 3 (7.7 %).

| Task | mean ms | cv b % | cv c % | pct | p | p (t) | sig | cv k3 | cv k5 | cv k10 | cv all | timer probe % | alloc probe % |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| category primitive | 28.340 | 1.10 | 1.03 | -0.28 | 0.408 | 0.413 | no | – | – | – | – | – | – |
| AddNodes (round 0) | 25.483 | 2.28 | 3.13 | 1.04 | 0.232 | 0.240 | no | 3.25 | 2.87 | 2.13 | 2.28 | 0.000 | 1.143 |
| AddNodes (round 1) | 25.910 | 3.48 | 2.89 | 0.79 | 0.435 | 0.440 | no | 4.84 | 4.54 | 4.07 | 3.48 | 0.000 | 1.121 |
| BulkImport (round 0) | 173.831 | 3.44 | 1.68 | -1.04 | 0.225 | 0.232 | no | – | – | – | 3.44 | 0.000 | 7.189 |
| BulkImport (round 1) | 538.814 | 2.00 | 1.88 | 0.47 | 0.443 | 0.448 | no | – | – | – | 2.00 | 0.000 | 9.151 |
| Checkpoint (round 0) | 0.882 | 1.29 | 1.86 | -0.14 | 0.774 | 0.776 | no | 5.47 | 5.36 | 1.39 | 1.29 | 0.006 | 0.001 |
| Checkpoint (round 1) | 0.888 | 1.29 | 1.03 | -0.61 | 0.097 | 0.105 | no | 2.15 | 1.94 | 1.72 | 1.29 | 0.006 | 0.001 |
| Ckpt_23 (round 0) | 30.182 | 4.99 | 20.03 | 3.49 | 0.465 | 0.469 | no | – | – | – | 4.99 | 0.000 | 0.019 |
| Ckpt_23 (round 1) | 30.949 | 6.79 | 3.74 | -1.09 | 0.530 | 0.533 | no | – | – | – | 6.79 | 0.000 | 0.019 |
| CloseDatabase (round 0) | 7.804 | 22.64 | 15.66 | 4.02 | 0.519 | 0.523 | no | – | – | – | 22.64 | 0.001 | 0.001 |
| CloseDatabase (round 1) | 8.377 | 4.96 | 18.30 | -2.10 | 0.614 | 0.617 | no | – | – | – | 4.96 | 0.001 | 0.001 |
| CloseSession (round 0) | 0.001 | 9.51 | 11.72 | 2.72 | 0.428 | 0.432 | no | – | – | – | 9.51 | 8.532 | 0.000 |
| CloseSession (round 1) | 0.001 | 28.01 | 17.98 | -4.35 | 0.554 | 0.557 | no | – | – | – | 28.01 | 8.299 | 0.000 |
| CreateDatabase (round 0) | 33.385 | 13.47 | 15.14 | 0.18 | 0.968 | 0.968 | no | – | – | – | 13.47 | 0.000 | 0.029 |
| CreateDatabase (round 1) | 27.872 | 7.84 | 5.60 | -0.57 | 0.791 | 0.792 | no | – | – | – | 7.84 | 0.000 | 0.033 |
| CreateIndex(range, node, N, id) (round 0) | 18.526 | 13.60 | 3.49 | -2.49 | 0.427 | 0.432 | no | – | – | – | 13.60 | 0.000 | 3.649 |
| CreateIndex(range, node, N, id) (round 1) | 47.296 | 3.01 | 2.45 | -0.57 | 0.513 | 0.517 | no | – | – | – | 3.01 | 0.000 | 5.372 |
| Expand100_100 (round 0) | 5.693 | 3.23 | 6.49 | 4.06 | 0.015 | 0.020 | yes | 2.55 | 2.63 | 2.42 | 3.23 | 0.001 | 2.004 |
| Expand100_100 (round 1) | 6.137 | 6.26 | 4.72 | -2.51 | 0.148 | 0.156 | no | 6.03 | 6.18 | 5.92 | 6.26 | 0.001 | 1.867 |
| ExpandRep_23 (round 0) | 186.706 | 2.28 | 4.28 | 2.88 | 0.009 | 0.013 | yes | – | – | – | 2.28 | 0.000 | 2.449 |
| ExpandRep_23 (round 1) | 147.854 | 5.74 | 4.64 | -1.53 | 0.352 | 0.358 | no | – | – | – | 5.74 | 0.000 | 1.814 |
| GraphDigest (round 0) | 311.923 | 1.21 | 1.86 | 0.55 | 0.271 | 0.278 | no | – | – | – | 1.21 | 0.000 | 6.394 |
| GraphDigest (round 1) | 1123.683 | 1.31 | 1.66 | 0.33 | 0.485 | 0.490 | no | – | – | – | 1.31 | 0.000 | 6.391 |
| OpenSession (round 0) | 0.019 | 21.51 | 25.78 | 17.03 | 0.040 | 0.047 | yes | – | – | – | 21.51 | 0.291 | 0.203 |
| OpenSession (round 1) | 0.025 | 27.95 | 41.68 | -1.47 | 0.895 | 0.895 | no | – | – | – | 27.95 | 0.194 | 0.120 |
| Point100_100 (round 0) | 5.765 | 5.66 | 7.39 | 1.46 | 0.487 | 0.491 | no | 4.65 | 4.77 | 5.13 | 5.66 | 0.001 | 1.827 |
| Point100_100 (round 1) | 5.924 | 5.67 | 4.93 | -2.83 | 0.088 | 0.096 | no | 5.64 | 5.11 | 5.50 | 5.67 | 0.001 | 1.728 |
| PointRep_23 (round 0) | 185.925 | 3.83 | 5.27 | 1.32 | 0.368 | 0.373 | no | – | – | – | 3.83 | 0.000 | 2.301 |
| PointRep_23 (round 1) | 141.439 | 5.38 | 4.67 | -2.64 | 0.093 | 0.102 | no | – | – | – | 5.38 | 0.000 | 1.670 |
| ResetSystemErase (round 0) | 4.318 | 31.73 | 28.63 | -9.68 | 0.290 | 0.297 | no | – | – | – | 31.73 | 0.001 | 0.001 |
| ResetSystemErase (round 1) | 2.429 | 18.97 | 5.52 | -5.99 | 0.173 | 0.181 | no | – | – | – | 18.97 | 0.002 | 0.003 |
| ScanLabel(label=N) [primitive: USE /public/lpg MATCH (n:`N`) RETURN n ] (round 0) | 15.850 | 1.34 | 1.42 | -0.09 | 0.830 | 0.832 | no | 2.08 | 1.75 | 1.47 | 1.34 | 0.000 | 7.910 |
| ScanLabel(label=N) [primitive: USE /public/lpg MATCH (n:`N`) RETURN n ] (round 1) | 40.831 | 1.27 | 1.27 | -0.35 | 0.381 | 0.386 | no | 1.58 | 1.41 | 1.30 | 1.27 | 0.000 | 7.911 |
| Scan_23 (round 0) | 377.136 | 1.45 | 1.70 | -0.05 | 0.928 | 0.928 | no | – | – | – | 1.45 | 0.000 | 7.657 |
| Scan_23 (round 1) | 957.164 | 1.85 | 1.97 | -0.04 | 0.950 | 0.950 | no | – | – | – | 1.85 | 0.000 | 7.803 |
| Seq | 7120.055 | 0.96 | 1.08 | 0.13 | 0.693 | 0.695 | no | – | – | – | 0.96 | 0.000 | 5.438 |
| Size_2 | 7114.589 | 0.95 | 1.08 | 0.15 | 0.645 | 0.647 | no | – | – | – | 0.95 | 0.000 | 5.440 |
| Write_23 (round 0) | 526.295 | 3.18 | 5.17 | 1.78 | 0.195 | 0.203 | no | – | – | – | 3.18 | 0.000 | 1.180 |
| Write_23 (round 1) | 628.622 | 4.64 | 4.49 | 0.07 | 0.964 | 0.964 | no | – | – | – | 4.64 | 0.000 | 1.137 |
