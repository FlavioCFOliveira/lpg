---
title: Benchmark framework calibration
status: frozen record
last-reviewed: 2026-12-19
related:
  - ../../technical-spec/quality-and-testing.md
---

# Benchmark framework calibration (rmp #129)

This record shows how precisely `tools/lpg-bench` measures on the reference machine: the false-positive share of A/A comparisons (one build against itself), the smallest planted change each suite detects, the probe overhead, and the smallest stable inputs and repetition counts. It is cited by TS-30 "Benchmark framework", Calibration. Raw results (every process's `results.jsonl`, logs, `compare.*`) stay in `~/.cache/lpg/bench/<comparison id>/`, outside the repository.

## Conditions

| Item | Value |
|---|---|
| Machine | AMD Ryzen 9 5900HX (8 cores, 16 threads), 31 734 276 KiB RAM, 2 GiB swap |
| Noise conditions (printed by every run; not changeable by the agent) | CPU governor `powersave`, boost on; the first process of each comparison starts right after the comparison's own `lab` build, so its load average reads 3 to 8 (the build's decaying average; nothing else ran) |
| Storage | `LPG_BENCH_WORK_DIR=/data/tmp/lpg-lab/cal-work`, ext4 on `/dev/nvme1n1p1`, Samsung SSD 970 EVO Plus 1TB; each comparison's work directories are deleted after it |
| Kernel, compiler | Linux 7.0.0-48-generic; rustc 1.100.1 (20ddd0171 2026-11-25) |
| Build | `cargo build --profile lab` (release with debug info, `-C force-frame-pointers=yes`), one build per comparison, shared by both competitors (`compare` without `--candidate`) |
| Code | `efd27b6` plus the uncommitted changes of rmp #129 (a frozen copy, `/data/tmp/lpg-lab/cal-src`, so that editing the documentation could not change the measured binary or `.alg` text); `lpg_commit` in every record: `efd27b6c79ddc45c00cb065012a60a8f634597ef-dirty` |
| Statistics | luceneutil's, unchanged: `iterations` 20, `warmup.sec` 5 (0 in `engine.alg` and `micro.alg`), `warm.skip` 3 (0 in `micro.alg`), `slow.skip.pct` 10, median per process, pooled sd, *p* = 1 − erf(*t*/√2), significant at *p* ≤ 0.05 |

## Method

* **Files.** The whole suites take from minutes to hours per process, so 20 A/A iterations (40 processes) and three planted comparisons per suite of them would far exceed the 8-hour budget. Each suite is represented by one subset file, `tools/lpg-bench/algs/calibration/<suite>.alg`, which keeps one task of each kind the suite measures, at two input sizes where the data allows (header of each file). Pilot processes (one each) took 7 to 21 s. The 26 comparisons (6 A/A, 18 planted, a second SNB A/A, one control comparison) took 5.1 h, each with its own `lab` build (about 1 min).
* **A/A.** `lpg-bench compare --baseline /data/tmp/lpg-lab/cal-src algs/calibration/<suite>.alg` (no candidate: one build, 20 processes per competitor, rotating order).
* **Sensitivity.** The same with `--candidate-set planted.task=<leaf> --candidate-set planted.cost=<N>%` for N = 1, 5 and 10: the candidate's planted task spins for N % of each run's own logic time inside the measured interval (`planted.cost=N%`, rmp #129).
* **Analysis** (scripts in the session scratch area, not kept): per task the rows of `compare.json` for metric `time_ns`; Student-*t* *p* recomputed from the printed *t* with 2*n* − 2 = 38 degrees of freedom; the binomial 95 % bound (the smallest *k* with P(X ≤ *k*) ≥ 0.95 for X ~ Bin(tested tasks, 0.05)); the cv of the per-process medians recomputed from the first *k* kept runs of each process with the framework's own selection (k = 3, 5, 10, all); the probe shares from each process's calibration (`empty_interval_ns`, `per_alloc_ns`) and the task's median run and allocation count.
* **Every key counts as a task**, as the report lists it: leaves, named sequences and category rows. Nested rows (a leaf and its sequence) measure the same work and are not independent; neither are the tasks of one process, which share its speed. The binomial bound assumes independent tasks, so it is optimistic for a comparison whose processes differ in speed.

## Precision (A/A)

One build against itself, 20 process iterations per competitor. Metric `time_ns`. "Leaf cv" is the range of the coefficient of variation of the per-process medians over the measured single-thread leaves (the full per-task tables are in the `aa-*.md` files).

| Suite | Comparison | Tasks tested | Significant (normal) | Share | Binomial 95 % bound | Within | Significant (Student-t) | Leaf cv range % |
|---|---|---|---|---|---|---|---|---|
| engine | `20261219T123925Z-compare-engine-4714F4872EDB1443` | 39 | 3 | 7.7 % | 4 (10.3 %) | yes | 3 | 1.27 to 6.26 |
| micro | `20261219T124521Z-compare-micro-666F2F0955587083` | 46 | 1 | 2.2 % | 5 (10.9 %) | yes | 1 | 0.74 to 4.85 |
| ldbc-snb | `20261219T125844Z-compare-ldbc-snb-223E2E792F0366FF` | 25 | 4 | 16.0 % | 3 (12.0 %) | no | 4 | 1.32 to 10.49 |
| ldbc-snb | `20261219T172447Z-compare-ldbc-snb-69834344E2470E5D` | 69 | 0 | 0.0 % | 7 (10.1 %) | yes | 0 | 0.70 to 12.89 |
| portal-base | `20261219T130956Z-compare-portal-base-DA402EAE9F793CB4` | 43 | 0 | 0.0 % | 5 (11.6 %) | yes | 0 | 0.46 to 6.96 |
| graphalytics | `20261219T132451Z-compare-graphalytics-331018E28E6A219B` | 28 | 1 | 3.6 % | 3 (10.7 %) | yes | 0 | 0.33 to 0.76 |
| algorithms | `20261219T133939Z-compare-algorithms-F6E1E8845864CA7` | 21 | 0 | 0.0 % | 3 (14.3 %) | yes | 0 | 1.45 to 5.51 |

* **Over the six first runs, 9 of 202 tested tasks were significant (4.5 %).** Only the first SNB run exceeded its bound.
* **Student-t** (38 degrees of freedom) changes one verdict of 202: graphalytics `CloseDatabase` round 1, *p* 0.0497 → 0.057. Not adopted (rmp #129 DECISION 2115).
* **Smaller rounds without figures:** the 10 000-node round of `portal-base.alg` (queries, lookups, load), the 500-vertex round of `algorithms.alg`, BFS and CDLP at *n* = 500 of `graphalytics.alg` and the SNB load ended within `warmup.sec` (5 s from the first task start, filled by the sampling and the load) and were dropped as warmup (counted in each report).

## The SNB share beyond its bound

The first SNB A/A found 4 of 25 tasks significant (bound 3): `CreateIndex(range, node, Post, id)` +1.70 % (*p* 0.011), `CreateIndex(range, node, Forum, id)` +1.19 % (*p* 0.037), their sequence `Indexes` +0.83 % (*p* 0.023) and the whole process `Seq` +0.39 % (*p* 0.018), all with the candidate slower: one process-wide difference counted at three nesting levels. The candidate − baseline difference of `Seq` was the same whichever competitor ran first (+0.40 % and +0.39 %), so it was not an order effect.

The investigation found a framework defect: the executor erased every label a task sets in its `setup`, so `SnbOp` and `SnbUpdate`, which choose their operation there, pooled the different operations of one type under one key and one median (IS1–IS7 cv 7.5 to 10.5 %, erratic from the first *k* kept runs). Fixed in `tools/lpg-bench/src/exec.rs` (the label is cleared before `setup`), with the regression test `b114_logic::a_label_set_in_setup_labels_the_run` (rmp #129 FINDING 2099).

**Re-measured** with the fix and a new root seed: 0 of 69 significant (bound 7); whole-process competitor effect −0.29 % (*t* −1.72), opposite to the first run's +0.40 % (*t* +2.41). A work-directory effect of constant sign is refuted; the first run's excess was a chance process-level difference counted at three nesting levels (rmp #129 TEST 2119).

**Competitor and position effects** (whole process, per comparison; d = candidate − baseline per iteration, C = mean d, P = half the difference between baseline-first and candidate-first means): in the six first A/A runs C = +0.14, −0.10, +0.40, +0.29, −0.04, +0.05 % (*t* +0.40, −0.84, +2.41, +1.71, −0.33, +0.10; combined Σ*t*/√6 = +1.41: no systematic bias), P = −0.16 to +0.60 %. The tasks of one process share its speed, and nested rows repeat one measurement, so the count of significant tasks in one comparison is overdispersed with respect to the independent-task binomial bound.

## Sensitivity

`--candidate-set planted.task=<leaf> --candidate-set planted.cost=N%`, 20 iterations. "Planted rows" lists the planted leaf per round (per operation for SNB, whose four IS3 operations are drawn by each comparison's static seed); "Other tasks" counts the unplanted tasks significant (planted leaf, its enclosing sequence and the root sequences excluded) against their binomial bound.

| Suite, planted leaf | Level | Planted rows: pct (p) | Detected | Other tasks significant / tested (bound) | Comparison |
|---|---|---|---|---|---|
| algorithms, PageRank, `Algorithm(042, …)` | 1 % | +1.88 % (0.091) | no | 1 / 17 (3) | `20261219T165312Z-compare-algorithms-7C5F342FD8D36E09` |
| algorithms, PageRank, `Algorithm(042, …)` | 5 % | +3.86 % (<0.0001) | yes | 4 / 17 (3) | `20261219T170344Z-compare-algorithms-AEDA0C898282ECD7` |
| algorithms, PageRank, `Algorithm(042, …)` | 10 % | +9.98 % (<0.0001) | yes | 0 / 17 (3) | `20261219T171415Z-compare-algorithms-DAB89CD0F4B419B1` |
| engine, `ScanLabel(label=N)` | 1 % | +0.23 % (0.814); +0.81 % (0.179) | no | 2 / 32 (4) | `20261219T135008Z-compare-engine-63B9E3980665EBD9` |
| engine, `ScanLabel(label=N)` | 5 % | +5.23 % (<0.0001); +5.03 % (<0.0001) | yes | 2 / 32 (4) | `20261219T135936Z-compare-engine-AC98308901A27FB1` |
| engine, `ScanLabel(label=N)` | 10 % | +10.86 % (<0.0001); +10.30 % (<0.0001) | yes | 2 / 32 (4) | `20261219T140537Z-compare-engine-BCAF524E04A6D93C` |
| graphalytics, `GraphalyticsKernel(pr)` | 1 % | +1.31 % (<0.0001); +1.95 % (0.007) | yes | 0 / 22 (3) | `20261219T160828Z-compare-graphalytics-59693A96E3F16C7F` |
| graphalytics, `GraphalyticsKernel(pr)` | 5 % | +5.92 % (<0.0001); +6.19 % (<0.0001) | yes | 0 / 22 (3) | `20261219T162320Z-compare-graphalytics-454E81FAFEA46AF5` |
| graphalytics, `GraphalyticsKernel(pr)` | 10 % | +11.21 % (<0.0001); +10.96 % (<0.0001) | yes | 0 / 22 (3) | `20261219T163813Z-compare-graphalytics-7D1EA670340C6A0A` |
| ldbc-snb, `SnbOp(IS3)` (4 operations) | 1 % | +1.15 % (0.272); +0.69 % (0.818); +0.72 % (0.671); +0.44 % (0.800) | no | 0 / 51 (5) | `20261219T145159Z-compare-ldbc-snb-712FB1C3DC849D13` |
| ldbc-snb, `SnbOp(IS3)` (4 operations) | 5 % | +2.01 % (0.358); +2.57 % (0.068); +1.99 % (0.418); +2.39 % (0.288) | no | 0 / 51 (5) | `20261219T150308Z-compare-ldbc-snb-E1A9D7306FC70CCB` |
| ldbc-snb, `SnbOp(IS3)` (4 operations) | 10 % | +10.09 % (<0.0001); +9.70 % (<0.0001); +11.32 % (<0.0001); +11.87 % (<0.0001) | yes | 2 / 51 (5) | `20261219T151425Z-compare-ldbc-snb-E96CF78398ABC014` |
| micro, `Micro(value.decode props:8 batch:100000 warmup:5)` | 1 % | +0.49 % (0.259) | no | 5 / 42 (5) | `20261219T141137Z-compare-micro-E11109E5819DC039` |
| micro, `Micro(value.decode props:8 batch:100000 warmup:5)` | 5 % | +4.45 % (<0.0001) | yes | 2 / 42 (5) | `20261219T142502Z-compare-micro-163103F19C98FD4D` |
| micro, `Micro(value.decode props:8 batch:100000 warmup:5)` | 10 % | +10.17 % (<0.0001) | yes | 2 / 42 (5) | `20261219T143831Z-compare-micro-904898F0899C218D` |
| portal-base, WCC, `Algorithm(083, …)` | 1 % | +1.08 % (<0.0001) | yes | 7 / 27 (3) | `20261219T152536Z-compare-portal-base-D9F00F9B0411250E` |
| portal-base, WCC, `Algorithm(083, …)` | 5 % | +4.69 % (<0.0001) | yes | 1 / 27 (3) | `20261219T154003Z-compare-portal-base-D3E2521E98C3660` |
| portal-base, WCC, `Algorithm(083, …)` | 10 % | +10.25 % (<0.0001) | yes | 7 / 27 (3) | `20261219T155424Z-compare-portal-base-A20D375450766F15` |

| Suite | Smallest planted change detected at *p* ≤ 0.05 | Planted leaf's cv (A/A unless stated) |
|---|---|---|
| engine | 5 % | 1.3 % |
| micro | 5 % | 1.7 % |
| ldbc-snb | 10 % | 3.1 to 9.6 % per operation, in the plant comparisons (each draws its own four IS3 operations) |
| portal-base | 1 % | 0.5 % |
| graphalytics | 1 % | 0.3 to 0.6 % |
| algorithms | 5 % | 4.6 % |

* The smallest detected change follows the cv: at 20 iterations, a change of 1.96 · √(2/20) = 0.62 × cv reaches *p* = 0.05 on average, and (1.96 + 0.84) · √(2/20) = 0.89 × cv is detected 80 % of the time.
* micro at 5 %: +4.41 % in time and +4.46 % in CPU, recomputed from the raw runs: the planted spin is 5 % of each run's logic by construction, so the logic itself ran about 0.6 % faster in the candidate (not investigated; boost on).
* ldbc-snb at 5 %: the planted shift shows in each operation's fastest run (mean of per-process minima +4.9 to +6.8 %), but the means of the per-process medians moved +2.0 to +2.6 % (cv 4.5 to 7.8 % per operation, 10 kept runs of 140 to 370 µs): about 1.5 standard errors below the plant.
* algorithms at 5 %: +3.86 % on the leaf (its cv 3.6 / 1.2 % in that comparison).
* The cv of one task differs between comparisons run at different times (PageRank entry 4.6 % in the A/A, 1.2 to 4.5 % in the plant comparisons), so the smallest detectable change is a property of the machine state during the comparison as much as of the task.
* Two portal-base plant comparisons (1 % and 10 %) found 7 of 27 unplanted tasks significant, the aggregation queries about +0.8 % slower in the candidate (competitor effect on `Queries_143` +0.82 % and +0.79 %); the 5 % comparison found 1 of 27. A comparison whose candidate had the same configuration with a plant that matches no task (same argument length, no spin; `20261219T173605Z-compare-portal-base-2AE3C4BE796B585A`) showed the queries +0.23 % (*t* +0.46) and 1 of 43 tasks significant: a configuration or argument-length difference alone does not cause the shift; its cause was not established (rmp #129 TEST 2120).

## Probe overhead

Per task: the timer probe (each process's calibrated empty measured interval, 40 to 50 ns) and the counting allocator (allocations per run × the calibrated cost per allocation, 3.5 to 3.9 ns on one thread, 7.1 to 8.2 ns contended for `shared` rows), each as a share of the task's median run (columns of the `aa-*.md` files).

* **Timer probe above 1 %:** only `CloseSession` (about 1 µs; 4.5 to 8.5 %), a control task the report marks `batch`. Every measured leaf is below 0.11 % (`SnbOp(IS4)`, 50 µs: 0.10 %).
* **Counting allocator above 1 %: 113 of 190 rows** of the six first A/A runs: engine 24 of 38 (`ScanLabel` 7.9 %, `BulkImport` 7.2 / 9.2 %, `GraphDigest` 6.4 %, `CreateIndex` 3.6 / 5.4 %, `Expand` and `LookupByIndex` ×100 1.7 to 2.4 %, `AddNodes` 1.1 %), micro 25 of 45 (`value.encode` 12.4 %, `gql.plan` 7.5 %, `value.decode` 6.3 %, `mvcc.visible` 3.7 %, `gql.parse` 2.6 %, `spill.map` 1.6 to 1.9 %), ldbc-snb 24 of 25 (index builds 6.2 to 6.5 %, operations 1.5 to 3.2 %), portal-base 26 of 33 (queries 2.4 to 3.0 %, WCC 2.5 / 2.8 %, PageRank 2.7 / 3.0 %, `BulkImport` 7.5 %), graphalytics 7 of 28 (SSSP 1.3 to 1.5 %, BFS 1.1 %, `BulkImport` 6.8 %), algorithms 7 of 21 (degree, PageRank, WCC 1.5 to 1.6 %, `BulkImport` 7.1 %).
* **Decision** (rmp #129 DECISION 2112): such rows carry the report note `allocProbe>1%`; they are not batched (batching does not lower a per-allocation share) and no estimate is subtracted. Both competitors carry the same overhead; `alloc.count=false` times a run without it.

## Smallest stable inputs and repetition counts

Stable: cv of the per-process medians at most 5 % over 20 processes. Repetition counts: the cv recomputed from the first *k* kept runs of each process (k = 3, 5, 10, all) with the framework's own selection (columns of the `aa-*.md` files). The result per suite is written in the "Calibration" block of every suite file's header.

| Suite | Smallest stable input | Not stable | Repetitions |
|---|---|---|---|
| engine | synthetic, 20 000 nodes, 80 000 edges: `ScanLabel` 1.3 %, `AddNodes` (tx.size 100) 2.3 %, `Checkpoint` 1.3 %, `GraphDigest` 1.2 %, `BulkImport` 3.4 %, `Expand` ×100 3.2 % | `LookupByIndex` ×100: 5.7 % at 20 000 and 80 000 nodes; `Expand` ×100 6.3 % at 80 000 | 13 runs (10 kept): within 0.9 points of 20 kept; 3 kept suffice except `Checkpoint` (5.5 %) |
| micro | a quarter of each micro file's batch or less: 0.8 to 4.9 % (0.7 to 2.3 % at the larger batch) | none of the 11 | 3 measured runs within 1.1 points of 20 |
| ldbc-snb | SF0.1 (smallest official scale): IS2, IC2, IC8, IC11, IC13 0.7 to 4.3 %, index builds 1.9 to 3.8 % | IS3 3.7 to 10.0 %; IS1, IS4, IS5, IS6, IS7 7.9 to 12.9 % (50 to 90 µs per run) | 13 runs (10 kept): IC8 needs all 10; others within 1.5 points from 3 |
| portal-base | dev-set sample of 40 000 nodes: queries 1.3 to 4.4 %, WCC 0.5 %, PageRank 0.7 % (WCC and PageRank 1.0 / 0.8 % at 10 000 nodes) | lookups ×100 7.0 % | 3 kept runs within 0.5 points of 10 |
| graphalytics | kgs prefix *n* = 500 (956 vertices): LCC, PR, SSSP, WCC 0.4 to 0.75 %; *n* = 1 000: all six 0.33 to 0.76 % | none | 3 kept runs: at most 1.4 % |
| algorithms | wiki-Talk prefix of 2 000 vertices: 035, 042, 063, 083, 093, 120 1.5 to 4.7 % | 034 degree 5.5 % | 8 runs (5 kept): 3 kept within 0.8 points |

## Decisions and findings recorded on rmp #129

| Comment | Subject |
|---|---|
| FINDING 2090 | `GraphalyticsKernel` kept its first round's sample under a by-round prefix size; fixed, test `b207_gaps::graphalytics_kernel_follows_a_by_round_prefix_size` |
| DECISION 2091 | Sensitivity plants a relative cost, `planted.cost=N%` |
| FINDING 2093 | `compare` could not build a competitor since rmp #217 (harness copy without `vendor/`); fixed, test `b121_compare::harness_copy_resolves_its_manifest_and_patches` |
| FINDING 2099 | Labels set in `setup` were erased (SNB operations pooled); fixed, test `b114_logic::a_label_set_in_setup_labels_the_run` |
| FINDING 2108 | Competitor and position effects |
| DECISION 2112 | Probe accuracy: `allocProbe>1%` flag, no re-batching |
| DECISION 2115 | Student-t refinement not adopted |
| DECISION 2116 | One representative subset file per suite |
| TEST 2095, 2096, 2098, 2100, 2104, 2106, 2110, 2118, 2119, 2120 | The measurements |

## Files

| File | Content |
|---|---|
| [aa-engine.md](aa-engine.md) | A/A per task, engine |
| [aa-micro.md](aa-micro.md) | A/A per task, micro |
| [aa-ldbc-snb.md](aa-ldbc-snb.md) | A/A per task, ldbc-snb, first run (operations pooled by the label defect) |
| [aa-ldbc-snb-2.md](aa-ldbc-snb-2.md) | A/A per task, ldbc-snb, second run (label fix) |
| [aa-portal-base.md](aa-portal-base.md) | A/A per task, portal-base |
| [aa-graphalytics.md](aa-graphalytics.md) | A/A per task, graphalytics |
| [aa-algorithms.md](aa-algorithms.md) | A/A per task, algorithms |

## Reproduce

```
# from tools/lpg-bench of the tree to calibrate, with the datasets prepared
# (.config/bench.sh datasets) and nothing else running:
export LPG_BENCH_WORK_DIR=<directory on persistent storage>
.config/bench.sh compare algs/calibration/<suite>.alg                     # A/A
.config/bench.sh compare algs/calibration/<suite>.alg \
    --candidate-set planted.task=<leaf name> --candidate-set planted.cost=5%   # sensitivity
```
