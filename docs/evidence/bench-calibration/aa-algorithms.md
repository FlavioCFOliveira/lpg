# A/A precision: `algorithms`

Comparison `20261219T133939Z-compare-algorithms-F6E1E8845864CA7` of `tools/lpg-bench/algs/calibration/algorithms.alg`, one build against itself, 20 process iterations per competitor (rmp #129). Metric `time_ns` (elapsed per run). Columns: the mean of the baseline's per-process medians in ms; the coefficient of variation (cv, %) of those medians for the baseline (b) and the candidate (c); the pct diff; *p* as lpg-bench computes it (normal, luceneutil `benchUtil.py:1528`) and *p* under Student's *t* with 2*n* − 2 degrees of freedom; whether *p* ≤ 0.05; the baseline cv recomputed from the first *k* kept runs of each process (k = 3, 5, 10, all; – where a process kept fewer runs, or the task ran on several threads); the timer probe and the counting allocator's overhead as a share of the task's median run (%).

**Share significant at p ≤ 0.05: 0 of 21 tested tasks (0.0 %); binomial 95 % bound for 21 tasks at 5 %: 3 (14.3 %); within the bound.** Under Student's t: 0 (0.0 %).

| Task | mean ms | cv b % | cv c % | pct | p | p (t) | sig | cv k3 | cv k5 | cv k10 | cv all | timer probe % | alloc probe % |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 034-degree_8 (round 1) | 589.954 | 4.68 | 3.96 | 0.47 | 0.732 | 0.733 | no | – | – | – | 4.68 | 0.000 | 1.553 |
| 035-betweenness-sampled_8 (round 1) | 1053.879 | 2.72 | 2.71 | -0.25 | 0.774 | 0.775 | no | – | – | – | 2.72 | 0.000 | 0.878 |
| 042-pagerank_8 (round 1) | 634.827 | 4.60 | 4.25 | 0.71 | 0.612 | 0.615 | no | – | – | – | 4.60 | 0.000 | 1.463 |
| 063-label-propagation_8 (round 1) | 1792.891 | 2.86 | 2.82 | 0.13 | 0.884 | 0.885 | no | – | – | – | 2.86 | 0.000 | 0.671 |
| 083-wcc_8 (round 1) | 608.882 | 5.07 | 4.36 | 0.56 | 0.706 | 0.708 | no | – | – | – | 5.07 | 0.000 | 1.526 |
| 093-kcore_8 (round 1) | 1109.079 | 2.52 | 2.43 | -0.09 | 0.906 | 0.906 | no | – | – | – | 2.52 | 0.000 | 0.927 |
| 120-triangle-count_8 (round 1) | 1785.422 | 1.53 | 1.49 | -0.16 | 0.740 | 0.742 | no | – | – | – | 1.53 | 0.000 | 0.515 |
| Algorithm(034, nodeLabels=V, relationshipTypes=E) (round 1) | 71.597 | 5.51 | 4.62 | 0.56 | 0.729 | 0.731 | no | 5.63 | 5.51 | – | 5.51 | 0.000 | 1.597 |
| Algorithm(035, nodeLabels=V, relationshipTypes=E, samplingSize=64, samplingSeed=0) (round 1) | 130.731 | 2.78 | 2.84 | 0.24 | 0.791 | 0.793 | no | 2.82 | 2.78 | – | 2.78 | 0.000 | 0.882 |
| Algorithm(042, nodeLabels=V, relationshipTypes=E) (round 1) | 78.510 | 4.57 | 4.35 | 0.92 | 0.518 | 0.522 | no | 5.33 | 4.57 | – | 4.57 | 0.000 | 1.473 |
| Algorithm(063, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) (round 1) | 223.705 | 2.85 | 3.02 | -0.04 | 0.963 | 0.963 | no | 2.82 | 2.85 | – | 2.85 | 0.000 | 0.672 |
| Algorithm(083, nodeLabels=V, relationshipTypes=E) (round 1) | 75.202 | 4.73 | 4.67 | 0.39 | 0.794 | 0.795 | no | 4.44 | 4.73 | – | 4.73 | 0.000 | 1.541 |
| Algorithm(093, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) (round 1) | 137.666 | 2.69 | 2.66 | -0.30 | 0.723 | 0.725 | no | 2.76 | 2.69 | – | 2.69 | 0.000 | 0.933 |
| Algorithm(120, nodeLabels=V, relationshipTypes=E, orientation=UNDIRECTED) (round 1) | 222.227 | 1.45 | 1.50 | -0.17 | 0.715 | 0.717 | no | 1.50 | 1.45 | – | 1.45 | 0.000 | 0.517 |
| BulkImport (round 1) | 221.876 | 3.12 | 4.20 | 0.15 | 0.896 | 0.897 | no | – | – | – | 3.12 | 0.000 | 7.107 |
| CloseDatabase (round 1) | 12.847 | 22.88 | 11.57 | -1.81 | 0.752 | 0.754 | no | – | – | – | 22.88 | 0.000 | 0.001 |
| CloseSession (round 1) | 0.001 | 14.15 | 20.20 | -1.29 | 0.813 | 0.815 | no | – | – | – | 14.15 | 5.926 | 0.000 |
| CreateIndex(range, node, V, id) (round 1) | 9.528 | 0.75 | 8.60 | 1.21 | 0.535 | 0.539 | no | – | – | – | 0.75 | 0.001 | 0.794 |
| OpenSession (round 1) | 0.019 | 30.78 | 26.38 | 0.48 | 0.958 | 0.959 | no | – | – | – | 30.78 | 0.376 | 0.193 |
| Seq | 14083.972 | 1.79 | 1.49 | 0.02 | 0.964 | 0.964 | no | – | – | – | 1.79 | 0.000 | 0.867 |
| Size_2 | 14079.386 | 1.79 | 1.49 | 0.02 | 0.963 | 0.963 | no | – | – | – | 1.79 | 0.000 | 0.866 |
