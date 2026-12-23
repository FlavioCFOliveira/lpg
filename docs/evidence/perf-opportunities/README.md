---
title: Performance opportunities, profiles and A/B measurements
status: frozen record
last-reviewed: 2026-12-23
related:
  - ../../technical-spec/quality-and-testing.md
---

# Performance opportunities (rmp #484)

This record shows where `lpg` spends CPU, memory and I/O on real data, and how much six prototypes save without changing a result. The prototypes are on branch `wt/13-perf` and are not part of Sprint 13. Each has a backlog task.

## Ranking

Order: measured share of the cost in the base. Source lines are at `d693999`. "Gain" compares a prototype with the binary before it.

| # | Task | Stack and source line | Share in the base | Gain measured | Loses |
|---|---|---|---|---|---|
| 1 | #501 | `Store::at_leaf` (`src/storage/btree/mod.rs:998`), below `get_stamped` (`:1152`) and `scan_leaf_visible` (`:1218`) | 55.2 % of CPU, SNB complex reads; 49.5 %, Portal BASE queries (both include the work inside the leaf) | `Message` scan 3.47 s to 2.89 s (-16.7 %); IC5 -12.9 %, IC3 -9.8 %, IC6 -8.8 %; Portal BASE scans -13 to -20 % | IS1, IS4 to IS7: +2.0 to +2.5 % wall; graph digest +2.2 % cycles; SNB import +2.5 % cycles |
| 2 | #500 | `Apply::change_leaf` (`src/storage/btree/write.rs:1407`), `node::leaf_change` (`node.rs:1562`) | 42.8 % of CPU, SNB updates; 18.9 %, commits with one writer | 10 000 updates 23.0 s to 15.2 s (-34.1 %), cycles -52.0 %; seven writers -5.4 %; recovery of 10 000 commits 982 ms to about 78 ms (-92.1 %) | no time; reads after updates +0.1 to +0.6 % instructions |
| 3 | #505 | `str::from_utf8` in `Reader::skip` (`src/types/record.rs:648`) | 21.7 % of CPU, index builds of Portal BASE | 15 index builds 1.99 s to 1.85 s (-7.3 %), cycles -9.7 % | graph digest +1.7 % wall; the check alone up to +19 % (3 ns) on text mostly not ASCII |
| 4 | #504 | `bipartite_matching_size` (`src/algo/matching.rs:643`), `memset` | 9.5 % of CPU, algorithm suite; 8.3 points in `memset` | three calls 13.5 s to 7.5 s (-44.7 %), cycles -38.4 % | none |
| 5 | #502 | `Elements` (`src/ops/bulk/fast.rs:1232`), `ops::bulk::model`, `malloc` | 8.9 % (`model`) and 8.7 % (`malloc`) of CPU, SNB load; 67.3 M allocations | allocations -15.0 % (SNB), -16.7 % (Portal BASE); load 4.13 s to 3.92 s (-5.3 %) | none |
| 6 | #503 | `Transaction::commit` (`src/tx/mod.rs:1474`), `Mvcc::notify_gc` (`src/tx/mvcc.rs:219`) | thread `lpg-gc` 3.0 % of CPU, SNB short reads with four threads | those reads -2.6 % wall, -4.7 % CPU | none |

- **#501 and #505 met a refutation condition that was set before the measurement.** Their prototypes are not adoptable as they are. The tasks ask for a version without the loss.
- **#500 was measured before its correction.** See "Limits".
- Five prototypes together, all but #504, against the base (`b6` against `b0`): SNB updates -33.3 % wall, complex reads -5.7 %, short reads with four threads -3.1 %. IC11 loses 3.5 % and the graph digest 1.8 %.

All tables are in [verdicts.md](verdicts.md).

## Rejected

| Change | Reason |
|---|---|
| Compare the keys of a leaf scan only up to its start (`4f2709b`, reverted in `b213d21`) | At most -2.7 % cycles in integrity checks and index builds on SNB, with no gain in wall time there; -0.8 % wall on the Portal BASE queries. Too small for the added code |
| Read only the nodes of the label in an index build | It breaks step 3 of the build in TS-18 (`docs/technical-spec/catalog-and-indexes.md`) |

## Conditions

| Item | Value |
|---|---|
| A/B and SNB profiles | wg80: Intel i5-10310U (4 cores, 8 threads), NVMe, ext4; CPUs 0 to 6; memory cap 8 GiB; governor `powersave` |
| Portal BASE profiles | wg50: Intel i5-7200U (2 cores, 4 threads), 11 GiB, NVMe, ext4; CPUs 0 to 2; memory cap 5 GiB; binary 1b583f9, one run per mode |
| Data | LDBC SNB SF0.1 (327 588 nodes, 1 492 038 edges); Portal BASE 2025 `dev` (725 511 nodes, 1 970 801 edges); synthetic graphs of the `.alg` files |
| Engine settings | `memory.cap` 256 MiB (recovery 64 MiB; Portal BASE algorithms 2 GiB); counting allocator off in timing runs; hardware counters on |
| Order | binaries interleaved, starting binary rotated each round; each run starts below 55 °C |
| Seed | `LPG_BENCH_SEED=20261223` |

### Binaries

Each adds one commit to the one before: `b0` d693999, `b1` f9d5795 (#505), `b2` 4f2709b (rejected), `b3` a0b4e6f (#502), `b4` 61a0211 (#501), `b5` 582ead4 (#503), `b6` b52995d (#500), `b7` d1b1965 (#504), `b9` 2c5fdcc (the head, with the correction of #500). `b0x` is a byte copy of `b0`: the control.

### Rule

Fixed before any prototype was measured (rmp #484, comment 4015): a change counts when Welch's |*t*| > 4 and it exceeds the difference between `b0` and `b0x`. A round with a thermal throttle event gives no time and no cycles. Rounds without one: SNB reads 5, updates 6, commits 6, recovery 5, **Portal BASE 4 of 8, one short of the five planned.** Under `powersave` the clock differs between runs of tasks that sleep, so cycles state their CPU cost, not CPU time.

### Method

`ab.py OUT ALG ROUNDS START BIN...` runs the binaries and writes one JSON line per run. `verdict.py FILE BASE:CANDIDATE...` prints the tables. The paths in `ab.py` are those of the measuring host. Allocations come from one further run per binary with the counting allocator on; the control differs from the base by 0.0 % there.

## Equal results

- In all 170 timed A/B runs every task ended without a failure, and each workload has one single set of query checks and graph digests over all its binaries and rounds.
- A mutant of each prototype makes at least one test fail. The control without a mutation fails only tests that depend on the path of the clone, and the damage test, which fails on the base too (#490).
- The head, merged with `wt/13-integration` (`fbc587a`): 1766 of 1767 tests pass. The failure, `the_kernels_equal_their_old_forms`, is a rare seed of a test after #480; the check that it trips over exists only on that branch. The boundary, B+tree, transaction and recovery suites pass three times, and the damage test passes with nine seeds that had failed before the fix of #490.
- **The correction of #500.** The merged suite found, with a new random seed, that a new version entry could carry a creation stamp that the base drops. No entry or result differs, but a leaf could split elsewhere, once with one page more. 31 of 400 seeds of `keeping_frozen_stamps_changes_no_entry_and_no_split` failed; with `2c5fdcc` none does.

## Profiles of the base

One recording per cell, in runs apart from the timing runs: leads, not measured differences.

| Dimension (tool) | Main finding |
|---|---|
| On-CPU (`perf record`) | SNB complex: `adj_chunk` 38.7 %, `get_stamped` 21.7 %. Short: `get_stamped` 19.1 %. Updates: `leaf_change` 42.8 %. Load: `Sorter` 13.0 %, `malloc` 8.7 % |
| Allocation (`heaptrack`) | `Cx::pull` 84.0 GB (complex), 25.7 GB (short), 17.4 GB (mix); `PageWriter::mark_logged` 842 MB in 10 000 updates; load 67.3 M allocations |
| Waiting (`sched_switch`) | commit: 1.22 ms for durability, of which `fdatasync` 0.93 ms; short: `lpg-gc` woken about 50 000 times in 6 s; no dominant lock |
| Disk (block tracepoints) | commit: flush p50 0.86 ms, p99 0.90 ms; load: writes p50 1.48 ms, p99 9.9 ms |
| System calls (`strace`, `perf trace`) | updates: 10 319 `fdatasync` for 10 000 commits; memory cap below the data: 5.11 M `pread64` |
| Page faults | few outside the load; there from `Sorter::push` |
| False sharing (`perf c2c`) | none dominant: 152 modified-line hits in 6 241 sampled loads with seven writers; 2 848 in 153 746 with seven readers |

Top-down shares of pipeline slots, in %, with misses of the last-level cache (LLC) and page walks:

| Workload, threads | Back end | Front end | Bad speculation | Retiring | LLC load misses | Page walks, % of cycles |
|---|---|---|---|---|---|---|
| Commit, 1 | 12.8 | 42.0 | 6.3 | 38.9 | 0.47 M | 1.8 |
| Commit, 7 | 15.9 | 36.8 | 6.9 | 40.4 | 0.84 M | 1.9 |
| Short reads, 1 | 21.2 | 38.0 | 5.3 | 35.5 | 6.2 M | 1.8 |
| Short reads, 4 | 18.4 | 38.0 | 6.2 | 37.3 | 26.3 M | 3.0 |
| Short reads, 7 | 15.4 | 38.1 | 7.1 | 39.4 | 35.1 M | 3.3 |
| Complex reads, 4 | 37.6 | 13.4 | 3.7 | 45.3 | 156.3 M | 0.8 |
| Updates, 1 | 13.1 | 31.8 | 6.2 | 48.9 | 1.7 M | 0.9 |
| Load | 14.7 | 21.3 | 3.5 | 60.5 | 20.7 M | 0.6 |
| Mix | 20.0 | 30.8 | 5.4 | 43.8 | not measured | not measured |

Tail latency (SNB, base): IS1 p50 130 µs, p99 673 µs; IS2 p99 3.76 ms; IC9 p50 449 ms, p99 1.02 s; update p50 2.16 ms, p99 7.2 ms, p99.9 12.5 ms.

### Not measured

- Hardware counters, waiting and disk of algorithms, checkpoint and recovery alone: only CPU profiles or A/B runs exist for them.
- Waiting with seven writers: the recording holds no usable window.
- User-space lock contention by lock: `lock:contention_begin` gave nothing usable. Waits come from the scheduler stacks.
- **`load-parallel` on Portal BASE has no complete heap run on wg50.** The first attempt was cut by its limit (rc 124 after 5 400 s). The second ended with rc 143 after 11 911 s: the kernel killed a process of its scope, whose peak had reached the cap of 5 GiB. The engine and heaptrack share that cap, and the engine's heap peaked at 347.8 MB, so the profiler's processes took most of it. The recording it left can be read. It covers 11 900 s: the three imports that complete (1, 2 and 4 sessions), the refused import with 8 sessions, and the last round up to its import with 16. Over it: 3 472.9 M calls to allocation functions, peak heap 347.8 MB, of which 262.6 MB in zeroed buffers. For totals per import, use the counts of the `plain` run of the same file (counting allocator, no stacks), and the heap profile of the SNB `load` file with one and four import sessions, with stacks.
- The import of `load-parallel` with 8 and with 16 sessions is refused at `memory.cap` 256 MiB in every complete run (51N72, memory cap reached). Its figures exist for 1, 2 and 4 sessions only: 319.8 s, 261.0 s and 219.4 s, with 496.6 M, 540.4 M and 582.4 M allocations.
- The I/O run of `load-bulk` on wg50 is that of the smoke test (rc 0, the same algorithm file, the whole import); it was not repeated. Its plain, CPU and heap runs are complete (rc 0).
- Overhead of the profilers, except the counting allocator: 15 % (`alloc`) and 7.6 % (`dealloc`) of the CPU of the bulk load.

## Limits

- **All figures of #500 except the round below were measured without `2c5fdcc`.** That round is one run per binary and only shows the order of magnitude. #500 requires the repetition.
- Allocation figures are one run per binary.
- The results hold for these hosts and data sizes. SF1 and larger data were not measured.
- The database UUID in the format (#489) is not in these binaries. #500 changes which bytes a leaf holds, so its evidence on redo and damage must be repeated there.

### One round of the corrected head

One run per binary, no throttle event, equal checks and digests, 2026-12-23, 21:08 to 21:19. Changes of `b9` against `b0` in %, beside those of the control `b0x`. `b9` holds #500 to #505 without the rejected change.

| Task | b0, wall ms | b9, wall ms | Wall | Cycles | Control, wall | Control, cycles |
|---|---|---|---|---|---|---|
| 10 000 SNB updates | 22018.1 | 14873.1 | -32.5 | -51.5 | -6.1 | -1.5 |
| Recovery, 10 000 commits | 968.6 | 84.0 | -91.3 | -96.6 | -1.4 | +0.2 |
| Recovery, 1 000 commits | 116.8 | 24.8 | -78.8 | -95.4 | +18.7 | -1.3 |
| Commits, seven writers | 92728.9 | 87120.4 | -6.0 | -5.4 | +0.4 | +0.3 |
| Commits, one writer | 16804.7 | 16215.5 | -3.5 | -23.2 | -3.0 | -0.9 |
| `Message` scan | 3656.7 | 2973.6 | -18.7 | -21.4 | -1.7 | -0.8 |
| 15 index builds | 2047.7 | 1785.8 | -12.8 | -9.8 | -2.8 | -0.4 |
| Complex reads | 10872.0 | 10184.7 | -6.3 | -6.0 | +0.2 | +0.3 |
| Short reads, one thread | 7628.1 | 7430.0 | -2.6 | -3.0 | +2.1 | +0.3 |
| Short reads, four threads | 5988.5 | 5836.5 | -2.5 | -4.3 | -0.5 | -0.1 |
| SNB import | 4244.8 | 4080.9 | -3.9 | -5.6 | -3.4 | -1.6 |
| Graph digest after recovery | 2939.1 | 3119.3 | +6.1 | +3.6 | +3.0 | +0.5 |

The gains of #500 keep their order of magnitude. One round proves no more than that.
