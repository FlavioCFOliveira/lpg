# A/A precision: `ldbc-snb`

Comparison `20261219T125844Z-compare-ldbc-snb-223E2E792F0366FF` of `tools/lpg-bench/algs/calibration/ldbc-snb.alg`, one build against itself, first run (operations pooled per type by the label defect of rmp #129 FINDING 2099), 20 process iterations per competitor (rmp #129). Metric `time_ns` (elapsed per run). Columns: the mean of the baseline's per-process medians in ms; the coefficient of variation (cv, %) of those medians for the baseline (b) and the candidate (c); the pct diff; *p* as lpg-bench computes it (normal, luceneutil `benchUtil.py:1528`) and *p* under Student's *t* with 2*n* − 2 degrees of freedom; whether *p* ≤ 0.05; the baseline cv recomputed from the first *k* kept runs of each process (k = 3, 5, 10, all; – where a process kept fewer runs, or the task ran on several threads); the timer probe and the counting allocator's overhead as a share of the task's median run (%).

**Share significant at p ≤ 0.05: 4 of 25 tested tasks (16.0 %); binomial 95 % bound for 25 tasks at 5 %: 3 (12.0 %); beyond the bound.** Under Student's t: 4 (16.0 %).

| Task | mean ms | cv b % | cv c % | pct | p | p (t) | sig | cv k3 | cv k5 | cv k10 | cv all | timer probe % | alloc probe % |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| CloseDatabase | 13.469 | 17.85 | 14.50 | 3.30 | 0.527 | 0.531 | no | – | – | – | 17.85 | 0.000 | 0.006 |
| Complex | 2886.226 | 0.83 | 1.55 | 0.16 | 0.691 | 0.693 | no | – | – | – | 0.83 | 0.000 | 1.690 |
| CreateIndex(range, node, Comment, id) | 180.094 | 3.08 | 2.10 | 0.43 | 0.605 | 0.608 | no | – | – | – | 3.08 | 0.000 | 6.276 |
| CreateIndex(range, node, Country, name) | 123.518 | 1.68 | 2.26 | 0.50 | 0.429 | 0.434 | no | – | – | – | 1.68 | 0.000 | 6.260 |
| CreateIndex(range, node, Forum, id) | 127.203 | 1.94 | 1.63 | 1.19 | 0.037 | 0.044 | yes | – | – | – | 1.94 | 0.000 | 6.244 |
| CreateIndex(range, node, Message, id) | 228.408 | 1.45 | 1.84 | 0.07 | 0.901 | 0.901 | no | – | – | – | 1.45 | 0.000 | 6.341 |
| CreateIndex(range, node, Person, id) | 123.659 | 1.99 | 4.31 | 1.68 | 0.118 | 0.126 | no | – | – | – | 1.99 | 0.000 | 6.245 |
| CreateIndex(range, node, Post, id) | 169.193 | 1.57 | 2.49 | 1.70 | 0.011 | 0.015 | yes | – | – | – | 1.57 | 0.000 | 6.478 |
| CreateIndex(range, node, Tag, name) | 131.297 | 2.20 | 4.38 | 0.77 | 0.486 | 0.490 | no | – | – | – | 2.20 | 0.000 | 6.216 |
| Indexes | 1087.829 | 0.83 | 1.39 | 0.83 | 0.023 | 0.029 | yes | – | – | – | 0.83 | 0.000 | 6.269 |
| Seq | 15073.476 | 0.49 | 0.55 | 0.39 | 0.018 | 0.023 | yes | – | – | – | 0.49 | 0.000 | 5.909 |
| Seq_52 | 27.539 | 2.34 | 2.40 | 0.71 | 0.342 | 0.348 | no | 5.10 | 4.69 | – | 2.34 | 0.000 | 1.653 |
| Short | 362.987 | 2.24 | 1.43 | 0.34 | 0.571 | 0.574 | no | – | – | – | 2.24 | 0.000 | 2.672 |
| SnbOp(IC11) | 33.220 | 1.32 | 1.87 | 0.20 | 0.690 | 0.692 | no | 5.74 | 3.60 | 3.47 | 1.32 | 0.000 | 1.532 |
| SnbOp(IC13) | 0.603 | 2.25 | 3.07 | 0.98 | 0.251 | 0.258 | no | 39.07 | 18.48 | 19.77 | 2.25 | 0.007 | 3.214 |
| SnbOp(IC2) | 10.983 | 1.62 | 1.66 | 0.43 | 0.407 | 0.412 | no | 5.13 | 2.06 | 1.63 | 1.62 | 0.000 | 1.830 |
| SnbOp(IC8) | 8.039 | 2.86 | 3.48 | -0.49 | 0.623 | 0.625 | no | 8.56 | 6.77 | 5.78 | 2.86 | 0.001 | 2.090 |
| SnbOp(IS1) | 0.083 | 7.51 | 9.13 | 4.60 | 0.090 | 0.098 | no | 14.08 | 14.93 | 13.69 | 7.51 | 0.061 | 1.649 |
| SnbOp(IS2) | 0.404 | 3.94 | 3.22 | 1.26 | 0.269 | 0.276 | no | 61.19 | 4.11 | 4.86 | 3.94 | 0.012 | 2.107 |
| SnbOp(IS3) | 0.122 | 10.06 | 10.78 | -0.82 | 0.803 | 0.805 | no | 48.30 | 44.20 | 46.97 | 10.06 | 0.022 | 2.289 |
| SnbOp(IS4) | 0.050 | 10.49 | 10.83 | 4.66 | 0.177 | 0.185 | no | 14.40 | 12.58 | 10.99 | 10.49 | 0.103 | 1.743 |
| SnbOp(IS5) | 0.051 | 9.59 | 11.36 | 4.50 | 0.187 | 0.195 | no | 9.21 | 9.14 | 9.38 | 9.59 | 0.101 | 1.751 |
| SnbOp(IS6) | 0.058 | 7.98 | 9.95 | 2.91 | 0.316 | 0.322 | no | 17.60 | 16.40 | 8.64 | 7.98 | 0.088 | 1.804 |
| SnbOp(IS7) | 0.057 | 7.48 | 10.05 | 4.30 | 0.136 | 0.144 | no | 7.26 | 9.11 | 7.39 | 7.48 | 0.090 | 1.909 |
| Warm | 825.834 | 1.89 | 1.08 | -0.48 | 0.325 | 0.331 | no | – | – | – | 1.89 | 0.000 | 1.417 |
