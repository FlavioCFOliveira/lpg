# RAM-bound test of the storage core: measurements (rmp #88)

Measured on 2026-12-11 for rmp #88: the storage core's memory does not grow with the size of the database. Design: [M-S8D](03-storage-core-design.md) D13 (Validation). Rules: [TS-08](../../technical-spec/storage.md#ts-08-buffer-pool-and-memory-cap) (accountant, Outside the cap, Bound, Caches) and [TS-30](../../technical-spec/quality-and-testing.md#ts-30-testing-and-conformance) Memory. Harness: `suites::ram_bound` (`src/suites/ram_bound.rs`). Query and algorithm workloads are rmp #96.

**Environment.** Linux 7.0.0-48-generic, AMD Ryzen 9 5900HX (16 logical CPUs), 30 GiB RAM, rustc 1.100.1, release profile (`cargo test -p lpg --lib --release`), glibc malloc with `MALLOC_ARENA_MAX=1` in the measured processes. Data on persistent storage: ext4 on `/dev/nvme1n1p1` (`LPG_LAB_EXT4=/data/tmp/lpg-lab`), `FsStorage` with real `fsync`. Memory cap 32 MiB. The figures are heap and resident-set sizes; no timing is asserted, and the durations quoted below are wall time of one run on a shared machine, given only to plan runs.

## 1. Method

- **Databases.** One graph per size, built by the fast initial load: generated nodes with labels `A`/`B` alternately and properties `p` (integer), `loc` (Cartesian point on a 1 000-wide grid) and `s` (48-byte string), one `NEXT` edge from each node to the next, and a hub with 10⁶ `T` edges to 1 000 leaves. N has 2 000 000 nodes (486.6 MB allocated on disk, 14.5 × the cap); 4N has 9 800 000 (1 895.8 MB, 3.90 × N; the 1 800 000 nodes beyond 4 × 2 000 000 offset the hub, which both sizes share).
- **Workloads**, in this order, each in a fresh child process on the database the earlier ones left: (1) clean open; (2) `MATCH (n) RETURN count(*)` and `MATCH (n:A) RETURN count(*)`; (3) `MATCH (h:Hub)-[:T]->(x) RETURN count(*)`, degree 10⁶; (4) `CALL point.nodesWithinDistance('A', 'loc', $c, $r)` with no point index; (5) `check_integrity`; (6) one transaction setting a property on every node (write-set spill, large path); (7) a snapshot reader open while every node is updated again in transactions of 100 000, then reading the old values; (8) open after a crash: a quarter of the nodes deleted (transactions of 5 000) and another quarter updated in one transaction, then the handle dropped without close (FR-DB-009); (9) half of the remaining nodes deleted (transactions of 5 000), garbage collection run to completion on the workload's thread with the collector's thread paused, close, reopen and count. Each workload asserts its result (counts, old versions seen by the long reader, an empty integrity report).
- **Measures per workload.** Accountant peak (the engine's `MemoryAccountant::peak`, restarted after the unmeasured open). Peak heap of the workload's thread (`allocation-counter` 0.8.1, the test binary's global allocator); memory one thread allocates and another frees (cache-slot buffers, committed write-key sets) is left out at both ends (`storage::memory::handed_off`), since the counter sees only its own thread's frees; the accountant bounds that memory. `VmHWM` of the process, restarted at the workload's start through `/proc/self/clear_refs` (value 5).
- **Assertion.** Accountant peak ≤ cap; 4N − N ≤ 2 MiB for the thread heap (`HEAP_TOLERANCE`) and ≤ 8 MiB for `VmHWM` (`HWM_TOLERANCE`). Both tolerances were fixed before the acceptance runs from the trial differences (trial at 100 000 / 2 200 000 nodes: heap ≤ 0.75 MB, `VmHWM` ≤ 5.4 MB apart from the effects in section 3). A structure of one byte per node would exceed the heap tolerance (4N has 7.8 million more nodes).
- **Command.** `LPG_LAB_EXT4=/data/tmp/lpg-lab cargo test -p lpg --lib --release suites::ram_bound -- --ignored --nocapture --test-threads=1` (the test is `#[ignore]`d; the release binary was built under the shared cargo lock and run outside it).

## 2. Result (acceptance run 3: passed)

| Workload | Accountant peak N / 4N (B) | Thread heap peak N / 4N (B) | Heap 4N − N (B) | `VmHWM` N / 4N (KiB) | `VmHWM` 4N − N (KiB) |
|---|---|---|---|---|---|
| 1 clean open | 1 917 945 / 1 917 945 | 1 124 157 / 1 124 157 | 0 | 11 112 / 11 244 | +132 |
| 2 node and label scans | 33 552 498 / 33 552 498 | 348 772 / 348 772 | 0 | 45 452 / 45 316 | −136 |
| 3 `Expand` of degree 10⁶ | 13 019 378 / 13 117 682 | 415 044 / 415 044 | 0 | 25 288 / 25 264 | −24 |
| 4 `nodesWithinDistance`, no index | 2 180 089 / 2 180 089 | 209 903 / 209 903 | 0 | 14 196 / 14 228 | +32 |
| 5 `check_integrity` | 33 547 257 / 33 547 257 | 230 024 / 230 024 | 0 | 43 560 / 44 168 | +608 |
| 6 one transaction updates every node | 33 552 911 / 33 553 329 | 9 861 673 / 9 861 673 | 0 | 52 432 / 52 552 | +120 |
| 7 long reader, heavy updates | 33 554 432 / 33 554 432 | 9 984 031 / 9 996 971 | +12 940 | 54 744 / 54 804 | +60 |
| 8 open after a crash | 33 552 320 / 33 552 320 | 1 136 965 / 1 148 642 | +11 677 | 44 608 / 44 268 | −340 |
| 9 mass delete, GC, reopen | 33 554 432 / 33 554 432 | 12 573 603 / 12 602 566 | +28 963 | 55 776 / 56 136 | +360 |

- The accountant's peak never exceeded the cap (33 554 432 B).
- The largest thread-heap excess at 4N is 28 963 B (tolerance 2 MiB); the largest `VmHWM` excess is 608 KiB (tolerance 8 MiB).
- **Peak space** (the AC names `/tmp/lpgram`; the databases ran in `/data/tmp/lpg-lab`, section 1): N 3.89 GB for the database directory, of which 638 MB in its `tmp/` spill directory; 4N 18.39 GB, `tmp/` 2.79 GB. Sampled every 50 ms by the parent; both databases deleted after the run.
- Duration of the whole run: 3 959 s; the 4N mass delete and collection (workload 9) took 925 s.

## 3. Defects the test found, and measurement effects it had to remove

Each item is a task comment on rmp #88 with its evidence.

| Found | Effect | Resolution |
|---|---|---|
| Unindexed `point.nodesWithinDistance` collected every element with a point into an uncharged `Vec` (`proc::builtin::elements`) | heap linear in the graph | filters as the cursor reads (`within_scan`) |
| `check_integrity` kept a 16-byte owner per data-file page, uncharged (`Store::check`) | 0.99 MB at N, 3.75 MB at 4N (run 2: the only failure) | one bit per page, reserved from the accountant (SQLite `aPgRef`); 230 024 B at both sizes |
| The lock table's `HashMap` never gave back its capacity | 5.83 MB kept, uncharged, after 5 000-node delete transactions (heaptrack) | `Table::shrink` below a quarter of the capacity |
| Dropping the handle stopped the WAL writer together with a checkpointer that could wait for a group | the 4N crash stage hung in `Wal::wait_lsn` (perf on the stuck process) | the writer stops last; deterministic test, ablation fails at the 30 s bound |
| `allocation-counter` counts only its own thread's frees | committed write-key sets freed by the collector's thread stayed counted: +11.8 MB at 4N in workload 9 | memory handed between threads uncounted at both ends (`handed_off`), bounded by the accountant |
| The collector's thread shared workload 9's collection by timing | thread heap 12.8, 22.0, 29.1 MB in three 4N runs | collector paused in workload 9; 12 578 050 B in three N runs |
| One process for all workloads | `VmHWM` carried allocator retention and cache warm-up (+21.6 MB, +35 MB) | one fresh process per workload |
| glibc per-thread arenas | `VmHWM` 53.6 / 54.3 / 91.6 MB for the same workload on copies of one database, while heaptrack's all-thread heap peak was 37.51 MB at N and 37.52 MB at 4N | measured processes run with `MALLOC_ARENA_MAX=1` |

**Deployment note (default allocator).** With glibc's default arenas a process at a 32 MiB cap reached 91.6 MB of resident memory in one workload-9 run. That excess is memory the allocator keeps after the engine freed it, not live memory (heaptrack above); lpg forbids `unsafe` and does not choose the allocator.

**Not a memory defect, outside this task.** A `delete_node` in a transaction whose write set has spilled costs about 2.5 ms (release), mostly reading and checksumming spill-run blocks (perf: `pread` 36.6 % of samples, `crc32c` ≈ 28 %); the mass deletes therefore run in transactions of 5 000 nodes. Reported for a follow-up task.

## 4. Storage-core RAM structures after rmp #88

Charged by this task: the catalog cache, the definitions, the token maps and the statistics map (one reservation, grown before each change and settled to the footprint after it; per-entry charges checked against measured heap in `catalog::tests::charge`), each registry overflow block (16 464 B), the integrity check's membership bitmap. Removed from the heap: the WAL segment-creation zero buffer (a static). The WAL group buffers were charged at open by rmp #79. The full list with each bound is TS-08's table.
