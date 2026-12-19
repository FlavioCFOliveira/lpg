# A/A precision: `graphalytics`

Comparison `20261219T132451Z-compare-graphalytics-331018E28E6A219B` of `tools/lpg-bench/algs/calibration/graphalytics.alg`, one build against itself, 20 process iterations per competitor (rmp #129). Metric `time_ns` (elapsed per run). Columns: the mean of the baseline's per-process medians in ms; the coefficient of variation (cv, %) of those medians for the baseline (b) and the candidate (c); the pct diff; *p* as lpg-bench computes it (normal, luceneutil `benchUtil.py:1528`) and *p* under Student's *t* with 2*n* − 2 degrees of freedom; whether *p* ≤ 0.05; the baseline cv recomputed from the first *k* kept runs of each process (k = 3, 5, 10, all; – where a process kept fewer runs, or the task ran on several threads); the timer probe and the counting allocator's overhead as a share of the task's median run (%).

**Share significant at p ≤ 0.05: 1 of 28 tested tasks (3.6 %); binomial 95 % bound for 28 tasks at 5 %: 3 (10.7 %); within the bound.** Under Student's t: 0 (0.0 %).

| Task | mean ms | cv b % | cv c % | pct | p | p (t) | sig | cv k3 | cv k5 | cv k10 | cv all | timer probe % | alloc probe % |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| BFS_13 (round 1) | 1012.281 | 0.96 | 1.54 | 0.28 | 0.484 | 0.488 | no | – | – | – | 0.96 | 0.000 | 1.024 |
| BulkImport (round 1) | 164.746 | 3.26 | 3.67 | 0.30 | 0.785 | 0.787 | no | – | – | – | 3.26 | 0.000 | 6.789 |
| CDLP_13 (round 1) | 1167.465 | 0.54 | 1.30 | 0.20 | 0.534 | 0.538 | no | – | – | – | 0.54 | 0.000 | 0.715 |
| CloseDatabase (round 0) | 13.076 | 19.10 | 2.04 | 3.55 | 0.409 | 0.414 | no | – | – | – | 19.10 | 0.000 | 0.001 |
| CloseDatabase (round 1) | 13.155 | 10.79 | 22.76 | -10.14 | 0.050 | 0.057 | yes | – | – | – | 10.79 | 0.000 | 0.001 |
| CreateDatabase (round 1) | 28.795 | 5.13 | 7.12 | 1.03 | 0.602 | 0.605 | no | – | – | – | 5.13 | 0.000 | 0.032 |
| GraphalyticsKernel(bfs) (round 1) | 70.082 | 0.76 | 1.54 | 0.26 | 0.492 | 0.496 | no | 1.16 | 1.06 | 0.76 | 0.76 | 0.000 | 1.055 |
| GraphalyticsKernel(cdlp) (round 1) | 88.615 | 0.51 | 1.27 | 0.14 | 0.645 | 0.647 | no | 1.39 | 0.70 | 0.51 | 0.51 | 0.000 | 0.714 |
| GraphalyticsKernel(lcc) (round 0) | 113.053 | 0.41 | 0.46 | 0.14 | 0.293 | 0.300 | no | 0.43 | 0.42 | – | 0.41 | 0.000 | 0.231 |
| GraphalyticsKernel(lcc) (round 1) | 292.540 | 0.33 | 0.53 | 0.13 | 0.350 | 0.356 | no | 0.53 | 0.41 | 0.33 | 0.33 | 0.000 | 0.215 |
| GraphalyticsKernel(pr) (round 0) | 31.107 | 0.63 | 0.70 | 0.21 | 0.312 | 0.318 | no | 1.13 | 1.09 | 0.63 | 0.63 | 0.000 | 0.825 |
| GraphalyticsKernel(pr) (round 1) | 81.485 | 0.34 | 1.36 | 0.34 | 0.274 | 0.281 | no | 0.62 | 0.47 | 0.34 | 0.34 | 0.000 | 0.764 |
| GraphalyticsKernel(sssp) (round 0) | 36.948 | 0.71 | 0.54 | -0.07 | 0.717 | 0.719 | no | 1.08 | 0.85 | 0.71 | 0.71 | 0.000 | 1.461 |
| GraphalyticsKernel(sssp) (round 1) | 98.035 | 0.67 | 1.36 | 0.31 | 0.362 | 0.368 | no | 0.87 | 0.73 | 0.67 | 0.67 | 0.000 | 1.329 |
| GraphalyticsKernel(wcc) (round 0) | 27.800 | 0.75 | 0.42 | -0.16 | 0.396 | 0.402 | no | 0.71 | 0.77 | 0.75 | 0.75 | 0.000 | 0.921 |
| GraphalyticsKernel(wcc) (round 1) | 72.571 | 0.71 | 1.59 | 0.45 | 0.250 | 0.257 | no | 0.80 | 0.76 | 0.71 | 0.71 | 0.000 | 0.857 |
| LCC_13 (round 0) | 1581.649 | 0.60 | 0.45 | -0.02 | 0.924 | 0.924 | no | – | – | – | 0.60 | 0.000 | 0.252 |
| LCC_13 (round 1) | 3915.886 | 0.37 | 0.56 | 0.17 | 0.248 | 0.256 | no | – | – | – | 0.37 | 0.000 | 0.226 |
| PR_13 (round 0) | 415.628 | 0.63 | 0.73 | 0.25 | 0.248 | 0.255 | no | – | – | – | 0.63 | 0.000 | 0.818 |
| PR_13 (round 1) | 1075.130 | 0.47 | 1.58 | 0.46 | 0.211 | 0.218 | no | – | – | – | 0.47 | 0.000 | 0.765 |
| ResetSystemErase (round 1) | 2.401 | 16.40 | 17.18 | 2.37 | 0.659 | 0.662 | no | – | – | – | 16.40 | 0.002 | 0.002 |
| SSSP_13 (round 0) | 591.628 | 0.56 | 0.58 | -0.06 | 0.751 | 0.753 | no | – | – | – | 0.56 | 0.000 | 1.295 |
| SSSP_13 (round 1) | 1394.689 | 0.76 | 1.27 | 0.26 | 0.434 | 0.439 | no | – | – | – | 0.76 | 0.000 | 1.267 |
| Seq | 20565.015 | 0.67 | 0.81 | -0.04 | 0.853 | 0.854 | no | – | – | – | 0.67 | 0.000 | 0.623 |
| Size_2 | 20560.856 | 0.67 | 0.81 | -0.04 | 0.852 | 0.853 | no | – | – | – | 0.67 | 0.000 | 0.623 |
| WCC_13 (round 0) | 371.091 | 0.74 | 0.89 | 0.08 | 0.768 | 0.770 | no | – | – | – | 0.74 | 0.000 | 0.915 |
| WCC_13 (round 1) | 960.126 | 0.75 | 1.52 | 0.41 | 0.278 | 0.285 | no | – | – | – | 0.75 | 0.000 | 0.856 |
| Warm (round 1) | 18.198 | 0.92 | 1.00 | 0.35 | 0.249 | 0.256 | no | – | – | – | 0.92 | 0.000 | 0.402 |
