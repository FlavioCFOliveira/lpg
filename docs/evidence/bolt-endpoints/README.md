# Bolt endpoints: cost of the protocol

What a statement costs over lpg's Bolt server and client, against the same statement through the Rust API in process (rmp #518). The full tables are in [tables.md](tables.md).

## Setup

* **Hardware:** AMD Ryzen 9 5900HX (8 cores, 16 threads), 30 GiB RAM, Samsung 970 EVO Plus 1 TB, ext4. Linux 7.0.0-48, rustc 1.100.1.
* **Noise:** CPU governor `powersave`, boost on, swap in use. The framework reports each one. The A/A comparisons below show what it amounts to.
* **Code:** `379c209` for the transport comparisons and the profiles; `17eea16`, `91d76b5` and `050ab57` where stated. Date: 2026-12-25.
* **Data:** LDBC SNB Interactive SF0.1, database on ext4, `memory.cap` 256 MiB. All pages stay in the cache.
* **Client and server:** both are lpg's, in the same process. Client CPU, allocations and memory are therefore part of every Bolt figure.
* **Transports:** `inprocess` (the Rust API), `memory` (a tokio duplex stream) and `tcp` (loopback). No TLS and no network, whose cost comes on top.
* **Method:** `.config/bench.sh compare algs/bolt/<file>.alg --baseline-set bolt.transport=<a> --candidate-set bolt.transport=<b> --iterations 10`. Every result is compared with the one in process; a difference voids the comparison. None occurred.

## A/A comparisons

The same build over `tcp` on both sides, 10 iterations.

* **Short reads:** no category differs by more than 2.0 %; none is significant.
* **Large results** (repeated at `050ab57`): at most 1.4 %; none is significant.
* **Writes:** IU2 to IU8 and `BoltInsert` differ by at most 3.8 %; none is significant. **IU1 differs by 18.3 % in throughput (*p* 0.039) with a cv of up to 28.8 %**, so its figures support no conclusion.

## Short reads (`reads.alg`)

The seven short reads of LDBC, one statement at a time. Mean latency:

| Read | In process | Bolt, memory | Bolt, TCP |
|---|---|---|---|
| IS1 | 94 µs | 128 µs | 163 µs |
| IS2 | 629 to 685 µs | 680 µs (+8.1 %) | 777 µs (+13.6 %) |
| IS3 | 174 to 178 µs | 216 µs | 252 µs |
| IS4 | 83 µs | 117 µs | 155 µs |
| IS5 | 87 µs | 122 µs | 159 µs |
| IS6 | 111 to 113 µs | 145 µs | 185 µs |
| IS7 | 367 to 417 µs | 415 µs (+13.0 %) | 511 µs (+22.5 %) |

* **A statement costs 34 to 51 µs more over memory and 69 to 94 µs more over TCP.** This is almost independent of the statement, so the shortest ones pay the largest share: +85 % for IS4 over TCP.
* CPU of the mix on one connection: +22 % over memory, +42 % over TCP. Allocations: +20 % and +19 %. Peak heap: at most +9.3 % (8 connections over memory, *p* 0.017); mostly within 3.5 %.

Throughput of the mix, reads per second. In process, two values: the baselines of the two comparisons.

| Connections | In process | Bolt, memory | Bolt, TCP |
|---|---|---|---|
| 1 | 2 884 / 2 763 | 2 584 (−10.4 %) | 2 291 (−17.1 %) |
| 2 | 6 431 / 6 187 | 5 658 (−12.0 %) | 4 931 (−20.3 %) |
| 4 | 10 842 / 10 444 | 9 664 (−10.9 %) | 8 485 (−18.8 %) |
| 8 | 13 772 / 13 519 | 12 814 (−7.0 %) | 11 769 (−12.9 %) |
| 16 | 12 057 / 11 784 | 11 236 (−6.8 %) | 10 849 (−7.9 %) |

**All three lose throughput from 8 to 16 connections**, in process included. Bolt is therefore not the cause; the machine has 8 cores. The cause was not analysed here.

## Large results (`results.alg`)

One statement that returns many rows, read to the end. The first three columns are at `379c209`, the last at `050ab57`, with the change described below.

| Result | In process | Bolt, memory | Bolt, TCP | Bolt, TCP, `050ab57` |
|---|---|---|---|---|
| Scalars | 462 to 465 ms | 517 ms (+12.1 %) | 534 ms (+14.9 %) | 552 to 555 ms |
| Nodes | 0.54 ms | 8.04 ms | 8.23 ms | 7.34 to 7.36 ms |
| Edges | 12.6 to 12.7 ms | 58.6 ms | 61.8 ms | 57.9 to 58.7 ms |
| Messages | 88 to 90 ms | 948 ms | 983 ms | 723 to 727 ms |

* **Nodes, Edges and Messages are not the same work on both sides.** In process, an element is a reference and its properties are read only when asked for. Bolt sends every element with its labels and properties. The ratios (5 to 15 times) are the price of reading, sending and decoding that content, not of the protocol alone. `Scalars` returns equal content on both sides, and is the fair measure: +12 % and +15 %.
* The figures of `Scalars` at the two commits come from separate sessions and cannot be compared with each other; the direct comparison below shows no difference.
* **Slow reader.** The client reads 1 000 rows, then pauses 5 ms. The peak live heap of client and server together is 1.6 to 1.7 MiB at `379c209` and 1.3 MiB at `050ab57`, while the whole result is about 49 MB. The task fails above 8 MiB. The time rises by 3.1 to 3.5 %.

## Writes (`writes.alg`)

One transaction per write, on one connection. Each commit is durable; the number of `fsync` calls is the same on every transport.

| Write | In process | Bolt, memory | Bolt, TCP |
|---|---|---|---|
| `BoltInsert` | 1.09 ms | 1.17 ms (+7.7 %) | 1.25 ms (+14.7 %) |
| IU2 to IU8 | 1.4 to 2.1 ms | +4.1 to +11.3 % | +12.0 to +19.6 % |
| IU1 | 4.1 ms | no conclusion (A/A) | no conclusion (A/A) |

## Where the time goes

CPU samples of `results.alg` over memory, at `379c209`:

| Part | Messages | Nodes | Edges | Scalars |
|---|---|---|---|---|
| Reading the contents of the elements (server) | 48.5 % | 44.4 % | 36.9 % | none |
| Decoding (client) | 17.8 % | 20.3 % | 14.2 % | 7.7 % |
| Running the statement (server) | 9.4 % | not recorded | not recorded | 64.0 % |
| Encoding (server) | 4.0 % | not recorded | not recorded | 2.9 % |

In the short reads over TCP, more than half of the CPU samples are in the kernel; encoding and decoding are about 2 %.

The wire layer alone: 6 to 16 ns to encode a scalar value and 26 to 78 ns to decode one; 78 ns and 274 ns for a node; 8 ns and 13 ns to frame and unframe a message of 100 bytes.

## Optimisation kept

**`91d76b5` shares the names of labels and properties.** The server used to copy the name of every label and property of every element: 2.3 M of the 13.6 M allocations of `Messages`. Before and after, over memory, 10 iterations (`17eea16` against `91d76b5`):

| Result | Time | *p* | Allocations |
|---|---|---|---|
| Messages | 959 to 723 ms (−24.6 %) | < 0.001 | −35.3 % |
| Nodes | 8.19 to 7.28 ms (−11.1 %) | < 0.001 | −29.6 % |
| Edges | 62.2 to 56.9 ms (−8.5 %) | < 0.001 | −17.9 % |
| Scalars | 526 ms, +0.0 % | 0.996 | 0 % |

## Costs left

* Reading the contents of the elements is the largest one: 37 to 49 % of the CPU of results with elements, before the change above.
* Decoding in the client: 14 to 20 %. A driver of another vendor has its own cost.
* The round trip through the kernel, for short statements over TCP.

## Limits

* One host. Client and server compete for the same cores.
* One data size (SF0.1), wholly in the cache. A read from the device would lower the share of Bolt.
* The transport comparisons precede `91d76b5`. The Bolt figures of results with elements at the current code are lower, as the last column of "Large results" shows.
* The raw results (`results.jsonl`, 3.8 GB) were not kept; [tables.md](tables.md) holds their figures.
