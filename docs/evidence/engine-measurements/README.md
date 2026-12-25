# Engine measurements at the release commit

The figures that close, or restate, the unverified points of TS-30 about the storage engine (rmp #22).

## Setup

* **Hardware:** AMD Ryzen 9 5900HX (8 cores, 16 threads), 30 GiB RAM, Samsung 970 EVO Plus 1 TB (NVMe). Linux 7.0.0-48, rustc 1.100.1.
* **File system:** ext4 on that device. `space.alg` also ran on XFS.
* **Code:** `050ab57`. Date: 2026-12-25. Nothing else ran on the machine.
* **Noise:** CPU governor `powersave`, boost on, swap in use, load average above 0.5. The framework reports each one.
* **Tool:** `tools/lpg-bench`, command `.config/bench.sh run algs/<file>.alg`.
* **Spread:** the micro-benchmarks give a coefficient of variation (cv) over *n* runs. **The engine files ran once, `readers.alg` twice, without an A/A comparison**: read their figures as one observation each, not as a mean.

## WAL volume and commit latency (point 2)

`algs/engine/wal-volume.alg`: one writer, all pages in the cache. WAL bytes per commit, by elements per commit:

| Write | 1 | 10 | 100 | 1 000 |
|---|---|---|---|---|
| Insert nodes | 8 283 | 8 816 | 21 711 | 103 622 |
| Insert edges, first per node | 8 504 | 10 987 | 56 581 | 263 168 |
| Set a property, first time | 16 231 | 17 238 | 51 318 | 266 458 |
| Set a property, again | 16 129 | 16 432 | 43 916 | 360 211 |

* The median commit takes 2.8 to 7.5 ms, and the 99th percentile 4.3 to 28 ms.
* A small commit costs one frame of 8 KiB. An update costs two: a second WAL group follows it, with a second `fsync`. The garbage collection that each commit wakes explains it by the code, but no profile has confirmed it (rmp #532).

`algs/engine/commit.alg`: insert of nodes, commits per second.

| Nodes per commit | 1 writer | 4 writers |
|---|---|---|
| 1 | 314 | 1 284 |
| 10 | 279 | 1 122 |
| 100 | 245 | 695 |
| 1 000 | 82 | 99 |

`algs/micro/wal.alg`: a WAL commit of one page takes 1.00 ms (cv 8.7 %, n = 20). Per commit it takes 0.97 ms with 1 thread, 0.26 ms with 4 and 0.078 ms with 16 (cv at most 1.7 %, n = 3).

## WAL kept during a backup (point 2)

`algs/engine/backup-wal.alg`: database of 336 MB, 4 writers, 100 nodes per commit, a checkpoint asked for every 16 MiB of WAL.

| Cache | Writers alone | Writers during the backup | Backup | WAL written meanwhile |
|---|---|---|---|---|
| 1 % of the data | 20 717 nodes/s | 12 412 nodes/s | 1.07 s | 5.7 MB |
| 10 % of the data | 84 503 nodes/s | 48 313 nodes/s | 0.52 s | 5.0 MB |

* The size of the WAL did not grow during either backup (101 MB and 50 MB, before and after). The backup was too short to fill a segment, so growth during a long backup is still unknown.
* **Defect found (rmp #531).** With the cache at 1 %, the writers alone appended 87 MB of WAL and no checkpoint ran. Large commits do not wake the checkpointer.

## Recovery time (point 2)

* `algs/engine/recovery.alg`, open after `SIGKILL`, checkpoints held off: 11 ms after 100 commits, 77 ms after 1 000 and 671 ms after 10 000.
* `algs/micro/wal.alg`, WAL read from the device: 60 ms for 16 MiB, 213 ms for 64 MiB and 887 ms for 256 MiB (cv at most 3.3 %, n = 3).

## Serial commit section (point 3)

`algs/engine/commit-section.alg`: serializable updates of existing nodes, no two writers on the same node. Commits per second:

| Writers | 1 | 2 | 4 | 8 | 16 |
|---|---|---|---|---|---|
| 1 node per commit | 513 | 1 586 | 2 955 | 4 964 | 6 599 |
| 10 nodes per commit | 486 | 928 | 1 463 | 2 370 | 3 399 |

* No transaction was rolled back.
* In a second run with `--profile cpu`, functions of `tx::commit` were on the stack in 5.4 % of the samples, garbage collection in 9.9 % and the allocator in 14.8 %. The CPU time of the section is therefore not what limits these rates. How long writers wait for the latch was not measured.

## Buffer pool and latches (point 5)

`algs/micro/pool.alg` and `algs/micro/latch.alg`:

* **Minimum pool size** (`pool.floor`, beside other users of memory, n = 10): 3.37 µs per access at 0.5 % of the cap, 2.72 µs at 1 %, 2.41 µs at 2 % and 2.35 µs at 5 % (cv at most 2.1 %). Halving the minimum of 1 % costs 24 %; doubling it saves 11 %.
* **Latch.** An uncontended read latch of `std` takes 4.1 ns (cv 1.1 %). A page found in the pool takes 29 to 96 ns, depending on how much of the data is touched. Another latch could therefore save at most 14 % of the shortest access without contention. When 16 threads share one latch, an acquisition completes every 71 ns.
* **Double caching.** A miss that the operating system's cache serves takes 2.6 µs, and one that goes to the device 62.7 µs, 24 times as long (cv at most 0.6 %, n = 10). This is the benefit of the second cache. The memory it takes was not measured.

## Space (point 6)

`algs/micro/space.alg`. Pages that a commit takes against the TS-05 estimate, inserting into one tree. Same counts on ext4 and XFS:

| Entries per commit | Estimate, largest | Taken, median | Taken, largest | Commits |
|---|---|---|---|---|
| 1 | 6 | 0 | 2 | 1 010 |
| 10 | 7 | 1 | 6 | 1 010 |
| 100 | 25 | 7 | 16 | 510 |
| 1 000 | 205 | 75 | 95 | 260 |
| 10 000 | 1 999 | 744 | 817 | 35 |
| 1 000, values of 16 bytes | 17 | 4 | 18 | 260 |
| 100, values of 2 000 bytes | 105 | 35 | 46 | 260 |

* One commit of 3 345 took more than its estimate. TS-05 allows for it: the estimate is not a bound, and the commit then extends the file again.
* **Extension of the file.** On ext4 it takes 2.7 to 3.2 ms and on XFS 6.8 to 7.2 ms, whatever its size from 4 to 256 MiB. A larger extent costs no more, so 64 MiB makes extensions rare at no cost in time.

## Parse time (point 8)

`algs/micro/gql.alg`, LDBC SNB short read IS7, n = 20: parse 21.9 µs (cv 1.0 %), bind 17.3 µs and plan 14.7 µs. The earlier figure for the parse was 21.7 µs.

## Extra rounds of synchronous algorithms (point 9)

`algs/engine/rounds.alg`: ALG-093 on three graphs of 65 536 nodes made of paths of 8, 64 and 512 nodes, with 57 344, 64 512 and 65 408 edges. Mean of 13 runs, second pass: 71.0, 77.4 and 98.3 ms. **Extra rounds cost time**: paths 64 times as long take 39 % more, with 14 % more edges.

## Trees (point 13)

`algs/micro/btree.alg`, n = 20:

| Operation | Time | cv |
|---|---|---|
| Lookup, all data in the cache | 1.62 µs | 0.4 % |
| Lookup, cache at 10 % of the data | 3.10 µs | 1.0 % |
| Lookup, cache at 1 % of the data | 3.20 µs | 0.7 % |
| Lookup, cache at 10 %, pages read from the device | 77.3 µs | 0.7 % |
| Search in one leaf | 317 ns | 0.7 % |

## Cache size and scale (point 13)

`algs/engine/cache.alg`: 1 M nodes and 4 M edges, 336 MB, read through the operating system's cache. "Cold" starts with that cache empty. Reads per second, one thread:

| Cache of lpg | One-hop expansion, cold | warm | Indexed lookup, cold | warm |
|---|---|---|---|---|
| 1 % of the data | 7 008 | 10 180 | 10 525 | 10 090 |
| 10 % of the data | 7 145 | 11 111 | 11 269 | 11 094 |
| 100 % of the data | 6 866 | 11 480 | 10 559 | 10 629 |

* A full scan reads 2.3 to 2.5 million nodes per second at every size.
* **The cache of lpg hardly changes these rates while the data fits in the operating system's cache.** The figures do not describe a database larger than RAM, which was not measured.

`algs/engine/scale.alg`, cache of 1 GiB:

| Edges | Database | Bulk load | Index on 1 property | Expansion, cold | Indexed lookup |
|---|---|---|---|---|---|
| 10 M (1 M nodes) | 738 MB | 683 000 elements/s | 0.5 s | 6 201 per second | 10 383 per second |
| 100 M (10 M nodes) | 7 195 MB | 528 000 elements/s | 4.9 s | 3 561 per second | 9 165 per second |

An earlier run of the same load, on `050ab57`, gave 643 000 and 527 000 elements per second. That run and the first of `cache.alg` timed the draw of the start nodes with the reads of their first round, so those reads are not used; both files now discard their first round.

## Readers beside writers and an index build (point 4)

`algs/engine/readers.alg`: 1 M nodes and 4 M edges, 336 MB; 4 reader threads for 10 s, alone and then beside a writer that sets a property on 20 batches of 100 nodes per second. The file ran twice. One-hop expansions per second, first run / second run:

| Cache | Garbage collection | Alone | Beside the writer |
|---|---|---|---|
| 1 % | none in the round | 17 452 / 17 435 | **5 616 / 10 217** |
| 10 % | none in the round | 17 150 / 17 416 | 17 293 / 16 282 |
| 1 % | every 100 ms | 16 945 / 16 286 | 16 637 / 16 007 |
| 10 % | every 100 ms | 17 174 / 16 463 | 16 444 / 16 041 |

* **The readers of the first round lose 41 % to 68 % beside the writer, in both runs; those of the later rounds lose at most 7 %.** The writer kept its rate in every round.
* The first round differs in two ways: no node has the property yet, and no garbage collection runs. It writes 32 MB of WAL against 16 to 27 MB later, and 2 or 3 of its transactions roll back against none later. **The cause was not located.**
* With garbage collection every 100 ms the readers lose at most 4.3 % beside the writer.
* The index build takes 0.65 to 0.69 s beside 4 scans. The scans read 8.3 M nodes per second beside it, against 7.8 to 8.2 M alone.
* The kernel ended both runs for memory after their last measurement (rmp #530); the tool had written every result.

