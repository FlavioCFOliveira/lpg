# A/A precision: `portal-base`

Comparison `20261219T130956Z-compare-portal-base-DA402EAE9F793CB4` of `tools/lpg-bench/algs/calibration/portal-base.alg`, one build against itself, 20 process iterations per competitor (rmp #129). Metric `time_ns` (elapsed per run). Columns: the mean of the baseline's per-process medians in ms; the coefficient of variation (cv, %) of those medians for the baseline (b) and the candidate (c); the pct diff; *p* as lpg-bench computes it (normal, luceneutil `benchUtil.py:1528`) and *p* under Student's *t* with 2*n* − 2 degrees of freedom; whether *p* ≤ 0.05; the baseline cv recomputed from the first *k* kept runs of each process (k = 3, 5, 10, all; – where a process kept fewer runs, or the task ran on several threads); the timer probe and the counting allocator's overhead as a share of the task's median run (%).

**Share significant at p ≤ 0.05: 0 of 43 tested tasks (0.0 %); binomial 95 % bound for 43 tasks at 5 %: 5 (11.6 %); within the bound.** Under Student's t: 0 (0.0 %).

| Task | mean ms | cv b % | cv c % | pct | p | p (t) | sig | cv k3 | cv k5 | cv k10 | cv all | timer probe % | alloc probe % |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| category AwardeeDegrees | 105.683 | 1.28 | 0.93 | -0.01 | 0.972 | 0.972 | no | – | – | – | – | – | – |
| category ContractsPerAwardee | 68.157 | 1.65 | 1.22 | 0.50 | 0.275 | 0.282 | no | – | – | – | – | – | – |
| category ContractsPerEntity | 76.581 | 1.46 | 1.16 | 0.49 | 0.240 | 0.247 | no | – | – | – | – | – | – |
| category PerCpvDivision | 83.562 | 1.51 | 1.18 | 0.45 | 0.290 | 0.297 | no | – | – | – | – | – | – |
| category PerNuts | 70.559 | 1.29 | 1.42 | 0.37 | 0.386 | 0.391 | no | – | – | – | – | – | – |
| category PerProcedureYear | 30.341 | 2.97 | 1.20 | -0.20 | 0.776 | 0.777 | no | – | – | – | – | – | – |
| category TopAwardeesByCents | 66.445 | 1.75 | 1.16 | -0.20 | 0.676 | 0.678 | no | – | – | – | – | – | – |
| category TopAwardeesByContracts | 64.152 | 1.82 | 1.20 | -0.10 | 0.839 | 0.840 | no | – | – | – | – | – | – |
| category TopContractingByContracts | 73.282 | 1.61 | 1.16 | -0.51 | 0.249 | 0.257 | no | – | – | – | – | – | – |
| category TwoHop | 7.115 | 4.35 | 3.21 | -0.65 | 0.592 | 0.595 | no | – | – | – | – | – | – |
| Algorithm(042, relationshipTypes=CONTRACTS, dampingFactor=0.85, maxIterations=20, tolerance=0.0000001) (round 0) | 12.502 | 0.84 | 1.06 | 0.49 | 0.109 | 0.117 | no | 1.05 | 1.20 | 0.97 | 0.84 | 0.000 | 2.729 |
| Algorithm(042, relationshipTypes=CONTRACTS, dampingFactor=0.85, maxIterations=20, tolerance=0.0000001) (round 1) | 46.192 | 0.72 | 0.79 | 0.21 | 0.390 | 0.396 | no | 1.16 | 0.76 | 0.81 | 0.72 | 0.000 | 3.011 |
| Algorithm(083, relationshipTypes=CONTRACTS, orientation=UNDIRECTED) (round 0) | 13.414 | 0.96 | 1.05 | 0.47 | 0.139 | 0.148 | no | – | – | – | 0.96 | 0.000 | 2.548 |
| Algorithm(083, relationshipTypes=CONTRACTS, orientation=UNDIRECTED) (round 1) | 50.038 | 0.46 | 0.53 | 0.07 | 0.650 | 0.653 | no | 0.67 | 0.71 | 0.61 | 0.46 | 0.000 | 2.780 |
| BulkImport (round 1) | 585.921 | 1.28 | 1.93 | 0.18 | 0.724 | 0.725 | no | – | – | – | 1.28 | 0.000 | 7.475 |
| CloseDatabase (round 0) | 12.003 | 10.67 | 32.56 | 11.67 | 0.168 | 0.176 | no | – | – | – | 10.67 | 0.000 | 0.003 |
| CloseDatabase (round 1) | 12.252 | 12.48 | 13.16 | -0.18 | 0.965 | 0.965 | no | – | – | – | 12.48 | 0.000 | 0.003 |
| CloseSession (round 0) | 0.001 | 17.27 | 17.44 | 5.09 | 0.366 | 0.372 | no | – | – | – | 17.27 | 7.087 | 0.000 |
| CloseSession (round 1) | 0.001 | 14.91 | 15.48 | 4.08 | 0.406 | 0.412 | no | – | – | – | 14.91 | 4.500 | 0.000 |
| CreateDatabase (round 1) | 27.346 | 3.86 | 4.91 | 0.31 | 0.827 | 0.828 | no | – | – | – | 3.86 | 0.000 | 0.030 |
| CreateIndex(range, node, Contract, idcontrato) (round 1) | 42.189 | 3.29 | 2.27 | 0.08 | 0.933 | 0.934 | no | – | – | – | 3.29 | 0.000 | 4.782 |
| Lookup100_100 (round 1) | 5.820 | 6.96 | 6.55 | 0.15 | 0.946 | 0.946 | no | 6.76 | 7.24 | 6.74 | 6.96 | 0.001 | 1.602 |
| LookupRep_23 (round 1) | 141.138 | 5.99 | 5.49 | -0.08 | 0.967 | 0.967 | no | – | – | – | 5.99 | 0.000 | 1.513 |
| OpenSession (round 1) | 0.028 | 40.14 | 21.36 | 5.90 | 0.567 | 0.570 | no | – | – | – | 40.14 | 0.182 | 0.101 |
| PageRank_23 (round 0) | 295.605 | 0.97 | 1.10 | 0.40 | 0.217 | 0.225 | no | – | – | – | 0.97 | 0.000 | 2.662 |
| PageRank_23 (round 1) | 1076.824 | 0.76 | 0.91 | 0.26 | 0.337 | 0.343 | no | – | – | – | 0.76 | 0.000 | 2.977 |
| Queries_143 (round 1) | 8587.344 | 1.23 | 0.98 | 0.33 | 0.353 | 0.359 | no | – | – | – | 1.23 | 0.000 | 2.660 |
| QueryAll [AwardeeDegrees: MATCH (e:`Entity`) WHERE EXISTS { MATCH (:`Contract`)-[:`AWARDED_TO`]->(e) } RETURN VALUE { MATCH (c:`Contract`)-[:`AWARDED_TO`]->(e) RETURN count(*) AS d } AS degree, count(*) AS awardees {}] (round 1) | 105.683 | 1.28 | 0.93 | -0.01 | 0.972 | 0.972 | no | 1.73 | 1.54 | 1.28 | 1.28 | 0.000 | 2.415 |
| QueryAll [ContractsPerAwardee: MATCH (c:`Contract`)-[:`AWARDED_TO`]->(e:`Entity`) RETURN e.`key` AS k, count(*) AS n, sum(c.`precoContratualCents`) AS cents {}] (round 1) | 68.157 | 1.65 | 1.22 | 0.50 | 0.275 | 0.282 | no | 1.74 | 1.93 | 1.65 | 1.65 | 0.000 | 2.693 |
| QueryAll [ContractsPerEntity: MATCH (e:`Entity`)-[:`CONTRACTS`]->(c:`Contract`) RETURN e.`key` AS k, count(*) AS n, sum(c.`precoContratualCents`) AS cents {}] (round 1) | 76.581 | 1.46 | 1.16 | 0.49 | 0.240 | 0.247 | no | 1.68 | 1.66 | 1.46 | 1.46 | 0.000 | 2.667 |
| QueryAll [PerCpvDivision: MATCH (c:`Contract`)-[:`HAS_CPV`]->(v:`CPV`) RETURN LEFT(v.`code`, 2) AS d, count(*) AS n, count(DISTINCT c.`idcontrato`) AS m, sum(c.`precoContratualCents`) AS cents {}] (round 1) | 83.562 | 1.51 | 1.18 | 0.45 | 0.290 | 0.297 | no | 1.76 | 1.89 | 1.51 | 1.51 | 0.000 | 2.996 |
| QueryAll [PerNuts: MATCH (c:`Contract`)-[:`IN_NUTS`]->(u:`NUTS`) RETURN u.`code` AS k, count(*) AS n, sum(c.`precoContratualCents`) AS cents {}] (round 1) | 70.559 | 1.29 | 1.42 | 0.37 | 0.386 | 0.391 | no | 1.40 | 1.45 | 1.29 | 1.29 | 0.000 | 2.750 |
| QueryAll [PerProcedureYear: MATCH (c:`Contract`)-[:`OF_PROCEDURE`]->(p:`Procedure`) RETURN p.`tipoprocedimento` AS t, c.`ano` AS y, count(*) AS n {}] (round 1) | 30.341 | 2.97 | 1.20 | -0.20 | 0.776 | 0.777 | no | 2.87 | 3.41 | 2.97 | 2.97 | 0.000 | 2.627 |
| QueryAll [TopAwardeesByCents: MATCH (c:`Contract`)-[:`AWARDED_TO`]->(e:`Entity`) RETURN e.`key` AS k, sum(c.`precoContratualCents`) AS cents ORDER BY cents DESC, k ASC LIMIT 10 {}] (round 1) | 66.445 | 1.75 | 1.16 | -0.20 | 0.676 | 0.678 | no | 1.67 | 1.90 | 1.75 | 1.75 | 0.000 | 2.652 |
| QueryAll [TopAwardeesByContracts: MATCH (c:`Contract`)-[:`AWARDED_TO`]->(e:`Entity`) RETURN e.`key` AS k, count(*) AS n ORDER BY n DESC, k ASC LIMIT 10 {}] (round 1) | 64.152 | 1.82 | 1.20 | -0.10 | 0.839 | 0.840 | no | 2.03 | 1.91 | 1.82 | 1.82 | 0.000 | 2.741 |
| QueryAll [TopContractingByContracts: MATCH (e:`Entity`)-[:`CONTRACTS`]->(c:`Contract`) RETURN e.`key` AS k, count(*) AS n ORDER BY n DESC, k ASC LIMIT 10 {}] (round 1) | 73.282 | 1.61 | 1.16 | -0.51 | 0.249 | 0.257 | no | 1.90 | 1.78 | 1.61 | 1.61 | 0.000 | 2.761 |
| QueryAll [TwoHop: MATCH (e:`Entity` {`key`: $key})-[:`CONTRACTS`]->(c:`Contract`)-[:`AWARDED_TO`]->(a:`Entity`) RETURN a.`key` AS awardee, count(*) AS contracts ORDER BY contracts DESC, awardee ASC {"key": String("502790610")}] (round 1) | 7.131 | 4.41 | 3.14 | -0.92 | 0.447 | 0.452 | no | 4.89 | 4.70 | 4.41 | 4.41 | 0.001 | 2.419 |
| QueryAll [TwoHop: MATCH (e:`Entity` {`key`: $key})-[:`CONTRACTS`]->(c:`Contract`)-[:`AWARDED_TO`]->(a:`Entity`) RETURN a.`key` AS awardee, count(*) AS contracts ORDER BY contracts DESC, awardee ASC {"key": String("506876330")}] (round 1) | 7.100 | 4.35 | 3.33 | -0.37 | 0.760 | 0.762 | no | 4.15 | 4.48 | 4.35 | 4.35 | 0.001 | 2.420 |
| ResetSystemErase (round 1) | 2.756 | 11.66 | 8.83 | 1.24 | 0.706 | 0.708 | no | – | – | – | 11.66 | 0.002 | 0.002 |
| Seq | 20656.648 | 0.56 | 0.53 | 0.28 | 0.099 | 0.107 | no | – | – | – | 0.56 | 0.000 | 2.907 |
| Size_2 | 20650.852 | 0.56 | 0.53 | 0.28 | 0.098 | 0.107 | no | – | – | – | 0.56 | 0.000 | 2.907 |
| WCC_23 (round 0) | 317.553 | 0.56 | 0.52 | 0.01 | 0.971 | 0.971 | no | – | – | – | 0.56 | 0.000 | 2.484 |
| WCC_23 (round 1) | 1167.057 | 0.63 | 0.64 | 0.11 | 0.592 | 0.595 | no | – | – | – | 0.63 | 0.000 | 2.747 |
