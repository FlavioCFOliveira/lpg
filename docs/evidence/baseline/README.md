# Performance baseline: lpg and Neo4j

The measured baseline of [NFR-PERF-002](../../functional-spec/non-functional-requirements.md#performance), rmp #517. It compares lpg with Neo4j only (user decision 2026-12-25). It sets no target: see [OQ-001](../../functional-spec/open-questions.md#oq-001).

## Summary

* **LDBC SNB BI, SF1: Neo4j answers 32 % more queries per second** on one connection and 26 % more on four. lpg needs 54 % of Neo4j's memory, and is faster in BI4, BI8, BI16 and BI20.
* **LDBC SNB Interactive, SF1: Neo4j is faster in 13 of the 14 complex reads**, by 2 to 7 times in most, and by 14, 15, 78 and 255 times in IC4, IC11, IC1 and IC7. **lpg is faster in the six short reads compared**, by 1.9 to 5 times, and in every update, by 2.4 to 4.3 times.
* **Micro-workloads: lpg answers one-hop reads about 3 times faster** through the same driver. It loses the two-hop read from a hub by 4.4 times, and with it the throughput of the whole mix (474 against 948 reads per second).
* **Updates:** lpg commits 410 LDBC updates per second on one connection, Neo4j 49.
* **With a cache of 7.7 % of the data** (SF0.1), Neo4j answers 2.6 times as many reads on one connection. With 8 connections lpg refuses 24 % of the reads for lack of memory, with an explicit error.
* **BI15 is not supported in lpg.** It needs a cheapest path over weights that the query computes, and lpg refuses the record constructor (feature GV45) of an equivalent `CALL`. On Neo4j it takes 9.7 and 9.9 s (variants a and b).

## Setup

* **Hardware** (NFR-PERF-006): AMD Ryzen 9 5900HX (8 cores, 16 threads), 30 GiB RAM, Samsung 970 EVO Plus 1 TB NVMe, ext4. Linux 7.0.0-48, rustc 1.100.1.
* **lpg:** 0.1.0, code of `050ab57`, behind its own Bolt server (`examples/bolt_host.rs`). The result files name `ceec2b4`, sometimes with `-dirty`: that commit and those changes hold only documentation and benchmark files.
* **Neo4j:** `neo4j:2026.09.0-community`, with the Cypher of LDBC's reference implementation.
* **Client:** one program built on the official Neo4j Go driver 6.4.0 (Go 1.27.5), Bolt 6.1, for both databases.
* **Limits:** the same for both: 12 CPUs for the server, 4 for the client, a hard memory limit without swap, the same node indexes, commits durable when they return. Neo4j's heap is three quarters of what its page cache leaves.
* **Isolation:** each database's default. **lpg is serializable, Neo4j read committed.**
* **Noise:** CPU governor `powersave`, boost on, swap in use, load average above 0.5. The spread of the iterations stands beside every figure. Nothing else measured at the same time.
* **Date:** 2026-12-25. **Tool:** `.config/compare3.sh run` ([TS-30](../../technical-spec/quality-and-testing.md)). Seed 516.
* **Result check:** both databases must return the same rows. They did, except in IS7 (below).

| Run | Data | Memory limit | Cache | Data on disk, lpg / Neo4j | Cache as a share of lpg's data | Iterations |
|---|---|---|---|---|---|---|
| Micro | layout graph | 8 GiB | 4 GiB | 80 / 516 MiB | more than 100 % | 4, repeated once |
| Interactive | SF1 | 8 GiB | 4 GiB | 1 808 / 2 150 MiB | 227 % | 2 |
| BI | SF1 | 8 GiB | 4 GiB | 2 544 / 2 743 MiB | 161 % | 3 |
| Interactive, small cache | SF1 | 1 GiB; Neo4j also 2 GiB | 128 MiB | 1 808 MiB / did not finish | 7.1 % | 2 |
| Interactive, small cache | SF0.1 | 3 GiB | 16 MiB | 208 / 686 MiB | 7.7 % | 4 |

## LDBC SNB BI

| | lpg | Neo4j |
|---|---|---|
| Queries per second, 1 connection | 0.409 ±0.2 % | **0.542** ±1.6 % |
| Queries per second, 4 connections | 1.03 ±11.4 % | **1.30** ±4.8 % |
| Server CPU per query, 1 connection | 2.44 s | **1.94 s** |
| Peak memory, 4 connections | **3 392 MiB** | 6 254 MiB |
| Load with indexes | 44.7 s | 48.9 s |
| Precomputation of BI19 and BI20 after a batch | 195 s | **12 s** |
| Time of one daily batch | 14 s | **10 s** |

Median latency in ms, one connection; in brackets, the spread of the iterations' medians. A ratio above 1 means that lpg is slower.

| Query | lpg | Neo4j | lpg / Neo4j |
|---|---|---|---|
| BI1 | 131.86 (2.4%) | 23.50 (3.4%) | 5.61 |
| BI2a | 238.94 (2.5%) | 84.61 (5.7%) | 2.82 |
| BI2b | 60.82 (4.3%) | 24.80 (9.2%) | 2.45 |
| BI3 | 3273.65 (1.7%) | 495.45 (3.0%) | 6.61 |
| BI4 | 9940.50 (0.4%) | 29460.79 (1.4%) | 0.34 |
| BI5 | 5.73 (8.0%) | 4.87 (3.7%) | 1.18 |
| BI6 | 2390.75 (0.6%) | 1013.45 (1.5%) | 2.36 |
| BI7 | 29.93 (3.1%) | 15.01 (0.8%) | 1.99 |
| BI8a | 52.49 (3.9%) | 6136.27 (3.0%) | 0.01 |
| BI8b | 2.16 (7.5%) | 90.90 (2.3%) | 0.02 |
| BI9 | 2520.78 (0.2%) | 1238.37 (1.6%) | 2.04 |
| BI10a | 394.79 (0.5%) | 87.88 (5.5%) | 4.49 |
| BI10b | 337.64 (0.9%) | 62.39 (5.7%) | 5.41 |
| BI11 | 12599.69 (0.2%) | 261.10 (6.4%) | 48.26 |
| BI12 | 18488.49 (0.8%) | 5242.88 (4.7%) | 3.53 |
| BI13 | 907.54 (0.5%) | 277.87 (5.8%) | 3.27 |
| BI14a | 1646.26 (1.4%) | 1220.54 (8.9%) | 1.35 |
| BI14b | 8.59 (5.5%) | 6.80 (3.7%) | 1.26 |
| BI16a | 410.52 (1.8%) | 1635.78 (2.8%) | 0.25 |
| BI16b | 0.68 (7.0%) | 2.65 (4.0%) | 0.25 |
| BI17 | 14.86 (2.9%) | 8.90 (7.7%) | 1.67 |
| BI18 | 7444.89 (0.7%) | 202.77 (4.5%) | 36.72 |
| BI19a | 381.68 (0.6%) | 212.99 (1.9%) | 1.79 |
| BI19b | 259.26 (0.7%) | 205.52 (6.1%) | 1.26 |
| BI20a | 3.27 (4.0%) | 11.90 (4.9%) | 0.27 |
| BI20b | 3.29 (6.2%) | 6.36 (16.8%) | 0.52 |

* **lpg in process** (without Bolt) gives 0.404 queries per second against 0.409 over Bolt: on this workload the protocol costs nothing measurable.
* The first execution after a cold start is in the result files as `check`. Some parameter sets return no row (BI16 and BI20a: all of them), so those queries measure only the search.

## LDBC SNB Interactive

Every read runs equally often: this is not LDBC's official mix. The median latency in ms, one connection:

| Query | lpg | Neo4j | lpg / Neo4j |
|---|---|---|---|
| IS1 | 0.30 (2.5%) | 1.37 (8.0%) | 0.22 |
| IS2 | 0.86 (3.0%) | 1.66 (2.1%) | 0.52 |
| IS3 | 0.57 (7.4%) | 1.78 (3.9%) | 0.32 |
| IS4 | 0.29 (4.2%) | 1.45 (1.6%) | 0.20 |
| IS5 | 0.30 (6.2%) | 1.30 (10.1%) | 0.23 |
| IS6 | 0.40 (14.3%) | 1.42 (2.8%) | 0.28 |
| IC1 | 664.80 (2.2%) | 8.54 (3.4%) | 77.88 |
| IC2 | 53.74 (0.7%) | 18.27 (0.8%) | 2.94 |
| IC3 | 1873.81 (0.4%) | 555.22 (0.6%) | 3.37 |
| IC4 | 116.13 (0.0%) | 8.20 (0.0%) | 14.16 |
| IC5 | 1898.97 (7.3%) | 445.12 (0.8%) | 4.27 |
| IC6 | 2384.46 (2.7%) | 532.94 (0.2%) | 4.47 |
| IC7 | 3714.06 (0.8%) | 14.56 (3.6%) | 255.14 |
| IC8 | 0.91 (9.5%) | 1.46 (0.7%) | 0.62 |
| IC9 | 2701.13 (1.8%) | 747.63 (0.9%) | 3.61 |
| IC10 | 706.22 (5.8%) | 102.50 (0.6%) | 6.89 |
| IC11 | 144.44 (3.0%) | 9.79 (1.4%) | 14.76 |
| IC12 | 671.09 (3.2%) | 106.76 (0.7%) | 6.29 |
| IC13 | 3.81 (0.2%) | 1.71 (4.9%) | 2.22 |
| IC14 | 421.00 (12.7%) | 83.36 (9.4%) | 5.05 |

Updates, one connection:

| Update | lpg | Neo4j | lpg / Neo4j |
|---|---|---|---|
| IU2 | 2.19 (1.4%) | 5.65 (15.2%) | 0.39 |
| IU3 | 2.14 (6.0%) | 5.56 (13.5%) | 0.39 |
| IU4 | 2.77 (8.2%) | 7.18 (11.7%) | 0.39 |
| IU5 | 2.04 (0.2%) | 5.35 (11.2%) | 0.38 |
| IU6 | 1.93 (4.5%) | 8.30 (5.9%) | 0.23 |
| IU7 | 2.89 (10.3%) | 9.89 (0.5%) | 0.29 |
| IU8 | 2.11 (9.3%) | 5.17 (30.3%) | 0.41 |

* **IS7 has no time: the results differ, and lpg's is right.** The reference text returns `CASE r WHEN null THEN false ELSE true END`. In Cypher null never equals null, so Neo4j reports a friendship that the dataset does not hold. Checked in the source file and in `cypher-shell`.
* Because of IS7, the tool gives no throughput for the reads as a whole.
* A few percentiles of Neo4j's updates exceed 1 s (IU3 and IU5, maximum 1.3 and 1.4 s). The cause was not looked for.
* This workload was not run with lpg in process. [bolt-endpoints](../bolt-endpoints/README.md) states the cost of Bolt on SF0.1.

## Small cache

Median latency in ms, one connection:

| Read | SF0.1, 16 MiB: lpg | Neo4j | SF1: lpg with 128 MiB | lpg with 4 GiB |
|---|---|---|---|---|
| IS1 | 0.29 | 1.36 | 0.35 | 0.3 |
| IS2 | 0.93 | 1.84 | 1.2 | 0.86 |
| IS3 | 0.55 | 1.55 | 0.94 | 0.6 |
| IS4 | 0.29 | 1.36 | 0.46 | 0.29 |
| IS5 | 0.3 | 1.26 | 0.43 | 0.31 |
| IS6 | 0.36 | 1.39 | 0.53 | 0.4 |
| IS7 | 0.96 | 1.51 | 2.41 | 0.85 |
| IC1 | 1.27 | 2.4 | 674.89 | 675.36 |
| IC2 | 12.1 | 8.23 | 76.16 | 53.73 |
| IC3 | 181.96 | 123.88 | 2234.6 | 1873.46 |
| IC4 | 4.64 | 2.2 | 190.83 | 116.5 |
| IC5 | 226.81 | 81.89 | 2171.27 | 1957 |
| IC6 | 282.88 | 78.59 | 3316.21 | 2396.66 |
| IC7 | 105.02 | 5.24 | 4728.95 | 3743.47 |
| IC8 | 7.53 | 6.1 | 1.16 | 0.91 |
| IC9 | 309.46 | 135.09 | 3396.65 | 2701.91 |
| IC10 | 192.22 | 21.78 | 933.5 | 728.2 |
| IC11 | 20.79 | 2.95 | 154.92 | 144.66 |
| IC12 | 107.14 | 77.76 | 755.48 | 681.41 |
| IC13 | 0.99 | 1.57 | 3.81 | 3.81 |
| IC14 | 64.47 | 24.52 | 500.35 | 468.57 |

* **SF0.1, limit 3 GiB, cache 16 MiB** (7.7 % of lpg's data, 2.3 % of Neo4j's): on one connection lpg answers 13.9 reads per second and Neo4j 36.4. Updates: 423 per second against 52.
* **With 8 connections lpg refuses 24 % of the reads** (594 of 2 520): `memory cap reached`, a transient error that the client may retry. The two settings do not mean the same: 16 MiB is the cap on **all** memory of lpg, queries included, while Neo4j has a heap of 2.2 GiB beside its page cache. The peak memory of the server's process group in the read phases was at most 2 868 MiB for Neo4j.
* The reads with 8 connections therefore have no verified figures for lpg, and the tool gives none for the queries it refused. The table comes from the samples of the phase with one connection, all of them successful.
* **SF1, limit 1 GiB, cache 128 MiB:** lpg completes the workload without an error. The limit includes the operating system's cache, so with 8 connections the server read 11.6 GB from the device per iteration.
* **Neo4j did not complete SF1 with little memory.** With 1 GiB its importer, and then the server while it built the indexes, were killed. With 2 GiB it had not finished its first phase after 18 minutes, against about 6 s for the same phase in lpg, and was stopped.
* With 1 GiB Neo4j did not start on SF0.1 either, which is why that run has a limit of 3 GiB. lpg had already completed it with 1 GiB.

## Micro-workloads

Reads of one node's neighbours (L1 to L3) and of two hops (L4), from a hub or from a node of low degree; L5 inserts. Median latency in µs, one connection:

| Workload | lpg | lpg in process | Neo4j | Repeat: lpg | in process | Neo4j |
|---|---|---|---|---|---|---|
| L1 hub | 183 | 84.9 | 496 | 185 | 85.1 | 500 |
| L1 low | 174 | 77.4 | 491 | 176 | 77.5 | 498 |
| L2 hub | 171 | 75.1 | 490 | 173 | 75.0 | 499 |
| L2 low | 174 | 77.1 | 503 | 174 | 77.0 | 507 |
| L3 hub | 782 | 703 | 649 | 777 | 707 | 661 |
| L3 low | 208 | 106 | 508 | 208 | 107 | 515 |
| L4 hub | 14377 | 14361 | 3262 | 14361 | 14442 | 3236 |
| L4 low | 650 | 561 | 611 | 642 | 560 | 615 |
| L5 | 1594 | 1265 | 4616 | 1602 | 1273 | 4628 |

| Reads or commits per second | lpg | lpg in process | Neo4j |
|---|---|---|---|
| 1 connection | 474 / 475 | 492 / 489 | **948 / 940** |
| 8 connections | 2 532 / 2 525 | 2 688 / 2 609 | **5 729 / 5 595** |
| Inserts (L5) | 603 / 606 | 748 / 758 | 91 / 90 |

* **The repeat agrees with the first run:** no throughput differs by more than 3 %, within the spread of up to 6 %. The comparison of even with odd iterations shows no significant difference in throughput.
* **L4 from a hub decides the mix.** It takes lpg 14.4 ms and Neo4j 3.3 ms; the other reads take less than 1 ms on both.
* Neo4j's 99th percentiles are higher: 2.4 to 7.8 ms, against 0.3 to 1.1 ms for lpg outside L4 from a hub.
* The driver itself, against a server that does nothing, takes 52 µs for one row and 4.0 ms for 5 000 rows. Both databases pay it.

## Where lpg spends its CPU under concurrent clients

[reads-concurrent.svgz](reads-concurrent.svgz) is the flame graph of `algs/bolt/reads.alg` over TCP, with 1 to 16 concurrent connections, on LDBC SNB SF0.1. A browser shows it after decompression (`gunzip -S z`). It covers the whole run: the load and the digest of the graph, which are not queries, take over half of the samples of the request threads.

* Throughput rises to 11 510 reads per second with 8 connections and **falls to 10 306 with 16**. One run each. The client shares the 8 cores.
* On the request threads, the queries take 23 % of the samples. Fetching one record from the tree (`Transaction::get`, all callers) takes 18 %, and evaluating expressions 14 %.
* On the server's Bolt threads, 31 % is sending the rows, nearly all of it the write to the socket (30 %). The kernel's own functions are not named (`kptr_restrict`).

## Losses of lpg and their tasks

| Loss | Factor | Task |
|---|---|---|
| IC7, IC4 | 255, 14 | #533 |
| IC1, IC11 | 78, 15 | #534 |
| BI11, BI18 | 48, 37 | #535 |
| BI3, BI12 | 6.6, 3.5 | #536 |
| L4 from a hub, IC10, IC12, IC14, IC6, IC5, IC9, IC3, IC2 | 2.9 to 6.9 | #538 |
| BI1, BI10, BI13, BI2, BI6, BI9 | 2 to 5.6 | #539 |
| Precomputation of BI19 and BI20 | 16 | #540 |
| Throughput from 8 to 16 connections | 0.90 | #541 |
| Reads refused with a 16 MiB cap and 8 connections | 24 % of the reads | #542 |

The causes in these tasks are hypotheses from the query texts: only the short reads were profiled.

## Limits

* One machine, one day, two to four iterations. The Interactive and BI runs have too few iterations for a test of even against odd ones.
* No scale above SF1, so no database larger than RAM.
* The operating system's cache counts in the memory limit, so a small `--cache` with a larger limit does not force reads from the device.

## Reproduce

```sh
.config/compare3.sh run --workload micro --database lpg,lpg-inprocess,neo4j --iterations 4
.config/compare3.sh run --workload bi --database lpg,lpg-inprocess,neo4j --iterations 3
.config/compare3.sh run --workload bi15 --database neo4j --iterations 3
.config/compare3.sh run --workload interactive --source snb:monster --database lpg,neo4j --iterations 2 --params 10 --repeat 3
.config/compare3.sh run --workload interactive --source snb:monster --database lpg --iterations 2 --params 10 --repeat 3 --cache 128M --memory 1G
.config/compare3.sh run --workload interactive --source snb:quick --database neo4j,lpg --iterations 4 --params 10 --repeat 3 --cache 16M --memory 3G
.config/compare3.sh run --workload driver
.config/bench.sh run algs/bolt/reads.alg --set bolt.transport=tcp --profile cpu
```

`LPG_BENCH_SEED=516`, and `LPG_BENCH_WORK_DIR` on persistent storage.
