# lpg Sprint 8 "Persistence first architecture": query-operator spill and disk-based algorithm projection (Q1–Q7)

- **Scope.** Read-only design study for `/data/dev/xumiga/lpg`, branch `feature/8-persistence-first-architecture`, HEAD `4ca897245f222889dd23ee1a165457b9861d2aa5`. Nothing in the repository was changed, built or run. Nothing was written to `rmp`.
- **Builds on** the storage-core design `storage-core-design.md` (cited "SC-Dn", tasks "T1–T14", "S1–S2"). In particular: SC-D12 shared spill facility (`<db>/tmp/`, checksummed `SpillFile`, `RunWriter`/`RunReader` with point lookups and range cursors, `Sorter` moved onto it), SC-D9 streaming cursors, SC-D10 ring, SC-D13 accounting. This study replaces the SC-D13 row "Query blocking operators, algorithm projection — charged, fail at cap — spill out of scope".
- **User decisions (binding, 2026-12-10)**, cited UQ1–UQ5: UQ1 blocking operators and bulk writes spill at their quota instead of failing with 51N72, a query fails only when the disk is full; UQ2 FR-ALG-004 changes to a disk-based projection; UQ3 spill files in `tmp/` via the storage abstraction, cleared at open; UQ4 validation = correctness tests + measured RAM bound, no timing; UQ5 licence rule (copy only MIT/Apache/BSD/PostgreSQL/public domain).
- **Method.** Source reading of lpg and of the references below; decisions follow patterns that recur across references (CLAUDE.md "Research and decision-making"). No experiment was run; no timing is claimed.
- **Labels.** UNVERIFIED = not confirmed against a primary source here. "Derived" = arithmetic on code, not measured.

## Reference clones (shallow, `--depth 1`, sparse where large)

| Path | Project | Commit | Licence | Size |
|---|---|---|---|---|
| `/tmp/datafusion` | apache/datafusion (sparse: physical-plan sorts/aggregates/spill, execution) | `7a36ea4bae764e5790c1e497bb8dd625d53676a8` | Apache-2.0 | 12 MiB |
| `/tmp/duckdb` | duckdb/duckdb (sparse: storage, execution, sorting headers) | `7d751a9e500aad3a61d4574133f80be3e29a0333` | MIT | 19 MiB |
| `/tmp/kuzu` | kuzudb/kuzu (sparse: graph, function/gds, algo extension, storage) | `89f0263cc7a1fd9c396d2c4953747a013556a7f9` (the commit lpg already cites, `src/query/exec/ops.rs:24-25`) | MIT | 4.7 MiB |
| `/tmp/postgres` | postgres/postgres (existing clone, reused) | `71e406cf…` | PostgreSQL | — |

Added: about 36 MiB in `/tmp`. GraphChi was not cloned: Kùzu settles the projection design (Q5). `/tmp/lpgram` was not touched. Rust 1.100.1 library source (`~/.rustup/.../library`) was read for one pattern.

---

## 0. Inventory of buffering structures in the code (the scope of Q1–Q5)

| # | Structure | Where | Today | Decision |
|---|---|---|---|---|
| 1 | `Sort` rows | `src/query/exec/ops.rs:920-988` | all rows in a `Vec`, `sort_by`, charged via `Held` | Q2: external sort |
| 2 | `Aggregate` groups + accumulators | `ops.rs:766-875`; `src/query/aggregate.rs` | `HashMap` + `Vec` of groups, charged | Q3 |
| 3 | `Distinct` seen keys | `ops.rs:878-917` | `HashSet<Vec<u8>>`, charged | Q3 |
| 4 | Write operator input rows | `src/query/exec/write.rs:391-401` | all input rows in a `Vec`, charged | Q4 |
| 5 | Write operator output queue | `write.rs:404-408` | every output row queued before the first is returned | Q4 |
| 6 | Write operator `written` elements | `write.rs:403`, `:161-252` | `Vec<Value>` per written element, **uncharged** | Q4 |
| 7 | `Expand` adjacency | `ops.rs:468, 515` | whole adjacency of one node | SC-D9 (T10), not here |
| 8 | Algorithm projection | `src/algo/projection.rs:192-461` | CSR arrays in RAM, charged (~24 B/node + ~64 B/edge reserved, derived, A§7) | Q5 |
| 9 | Algorithm derived graphs `Net`, `Simple`, adjacency copies | `src/algo/community.rs:216-330`; `src/algo/kernels.rs:498-585`; `src/algo/components.rs:648-650`; `src/algo/cycles.rs:303` | O(E) copies in RAM, `Net` **uncharged** | Q5 |
| 10 | Algorithm outputs | `src/algo/mod.rs:502-516` (`Output::Rows` `Vec<Vec<Value>>`, `NodeFloats` `Vec<f64>`), `Run::emit` `:476-484` | all result rows in RAM, charged | Q4/Q5 |
| 11 | Algorithm write-back | `src/algo/mod.rs:831, 872-925, 961-1019` | `pairs: Vec<(u64, Value)>` O(rows) and `written: Vec` per element | Q4 |
| 12 | Transactional import maps | `src/ops/bulk/import.rs:201-209` (`map`, `skipped`, `unique`) | O(records), charged, fail at cap | Q4 |
| 13 | Link-prediction functions | `src/algo/functions.rs:373-470` | two neighbour `BTreeSet`s, O(degree), uncharged | Q5 (class A*) |
| — | `Apply`, `Call`, `Filter`, `Project`, `Scan` queues | `ops.rs:563-760, 274-453` | at most one batch | none needed |
| — | Joins | none: there is no join operator; `src/query/plan/join.rs` orders `Expand`/`Apply` chains | — | none needed |
| — | `LIMIT` / top-k | not supported: GQ13 rejected by the binder (`src/query/binder/statements.rs:174-180`; `src/query/plan/mod.rs:21`) | — | none (Q2) |
| — | `COLLECT_LIST`, percentiles | not supported (`src/query/aggregate.rs:17`, GF10); the aggregates are `COUNT(*)`, `COUNT`, `SUM`, `AVG`, `MIN`, `MAX`, `STDDEV_SAMP`, `STDDEV_POP` (`aggregate.rs:32-42`) | — | Q3 covers exactly these |

---

## 1. Shared patterns

1. **One external-sort engine.** Every spill path is expressed with the existing `Sorter` (`src/storage/sort.rs`, on SC-D12 files) or with an append-only spill file. No hash-partition files, no recursion. Recurring in: PostgreSQL `tuplesort.c`/`logtape.c`, DataFusion `ExternalSorter` and its aggregation replay through a sort-preserving merge (`/tmp/datafusion/datafusion/physical-plan/src/aggregates/spill.rs:41-48`), SQLite `vdbesort.c` (already cited in `sort.rs:17-21`).
2. **Identical results whether or not an operator spills.** Every spilled path processes rows in the same order as the in-RAM path: a per-operator input sequence number `seq` is part of every sort key, and no partial aggregate state is ever merged with another (floating-point sums keep their order). This is stricter than DataFusion and DuckDB, which merge partial states.
3. **Spill is decided by a refused reservation, under a per-operator quota.** DataFusion: "If the allocation fails, the operator must either first free memory (e.g. by spilling to local disk) and try again, or error" (`/tmp/datafusion/datafusion/execution/src/memory_pool/mod.rs:70-72`). PostgreSQL: per-operator `work_mem` (`/tmp/postgres/src/backend/utils/misc/postgresql.conf.sample:147-148`).
4. **Semi-external graph processing.** Edge-sized data (CSR, edge properties, derived graphs) lives on disk; per-node algorithm state stays in RAM, charged. Recurring in Kùzu: adjacency read from its on-disk CSR in chunks (`/tmp/kuzu/src/include/graph/on_disk_graph.h`, `OnDiskGraphNbrScanState::getChunk`, `getNbrNodes` spans of `DEFAULT_VECTOR_CAPACITY`), per-node state allocated as non-evictable buffer-pool memory that fails when the pool is full (`/tmp/kuzu/src/storage/buffer_manager/memory_manager.cpp:55-66`; `/tmp/kuzu/src/function/gds/gds_frontier.cpp:105-110`; `/tmp/kuzu/extension/algo/src/function/k_core_decomposition.cpp:175-183`).
5. **Temporary files are read by positioned reads with a private buffer, relying on the kernel cache.** PostgreSQL `BufFile` holds one block buffer per temporary file (`/tmp/postgres/src/backend/storage/file/buffile.c:104`) and is not read through shared buffers. Kernel page-cache pages are not mapped into the process, so they do not count in the RSS the UD6 check measures (SC-D10 point 4b).

---

## Q1. Per-operator memory quota and spill trigger

### Decision
A spillable consumer (Sort, Aggregate, Distinct, Write spools, import maps, projection build sorters, algorithm output spools) holds a **`Workspace`**: a `Held`-like reservation with a quota **Q_op = min(64 MiB, cap / 16)** (provisional, like SC-D2's Q). It grows in chunks of 128 KiB (`CHUNK`, `src/query/exec/mod.rs:70`) through the existing path (transaction limit check, then `pool.reserve`, which evicts before refusing; `mod.rs:283-305`). **`Workspace::try_grow(cx, bytes) -> Result<bool>` returns `false` instead of failing** when the growth would pass Q_op, when the cap refuses (`MemoryLimit`, 51N72), or when the transaction memory limit refuses (51N73). On `false` the consumer spills and continues inside its minimum workspace.

### Design
- **Minimum workspace** W_min = the sorter minimum, 64 KiB (`sort.rs:62` `MIN_MEMORY`), plus one SC-D12 file buffer (64 KiB). It is reserved when the consumer first spills. If the cap refuses W_min, the statement fails with 51N72: the only memory failure left (a statement cannot run with less than its minimum workspace). ENOSPC fails it with the storage-full GQLSTATUS (SC-D12, FR-REC-007).
- **Several spillable operators in one plan** each have their own Q_op; every byte still passes the accountant, so the cap holds (TS-08). Operators with two sorters alive at once (Aggregate sorted mode, Distinct) split Q_op in halves.
- **Q_op ≤ cap/16** bounds how much of the buffer pool one operator can evict (the pool evicts frames before refusing, `pool.rs:575-588`), so one large sort cannot empty the cache.
- **Transaction memory limit (FR-API-007, 51N73).** A spillable consumer treats the limit as one more bound and spills; non-spillable reservations keep failing with 51N73. Reason: UQ1's intent (memory never fails a query) and FR-API-007's "the memory limit SHALL cover the memory the transaction holds", which a spilling operator still satisfies. Listed for user confirmation (§Open points).
- **Test hook.** A crate-internal override of Q_op (`EngineCore::spill_quota_override: Option<u64>`, set only by tests) forces spilling at any size, as PostgreSQL's injection point `hash-aggregate-spill-1000` (`/tmp/postgres/src/backend/executor/nodeAgg.c:1891-1896`) and DuckDB's `DebugForceExternalSetting` (`/tmp/duckdb/src/execution/aggregate/radix_ht_sink.cpp:23, 294`) do.
- **Ownership.** Operators are `Box<dyn Operator>` owned by a `Send` cursor moved into `spawn_blocking` (`mod.rs:17-21`); `Sorter<'a>` borrows the engine (`sort.rs:216-234`). The sorter and spill files must hold an `Arc` handle to the storage and accountant instead (T15).

### References
- PostgreSQL `work_mem` per operator, `hash_mem_multiplier` (`postgresql.conf.sample:147-148`); `hash_agg_check_limits` enters spill mode on memory or group-count limits (`nodeAgg.c:1870-1912`). PostgreSQL licence. **Adopted:** fixed per-operator quota.
- DataFusion `MemoryReservation::try_grow` failure triggers spill (`execution/src/memory_pool/mod.rs:64-99`; `ExternalSorter::reserve_memory_for_batch_and_maybe_spill`, `physical-plan/src/sorts/sort.rs:1220-1250`); merge workspace pre-reserved (`sort.rs:1200-1214`). Apache-2.0. **Adopted:** refusal-driven spill, minimum workspace reserved before merging.
- DuckDB `TemporaryMemoryManager` assigns reservations dynamically with a minimum of `min(512 blocks per thread, memory / 16)` (`/tmp/duckdb/src/include/duckdb/storage/temporary_memory_manager.hpp:69-94`). MIT. **Adopted:** the 1/16 divisor only.

### Rejected
- **Fail at the cap (today, 51N72)**: forbidden by UQ1.
- **Greedy refusal only, no quota (DataFusion `GreedyMemoryPool`)**: one operator would evict the buffer pool down to its 1 % floor before spilling.
- **Fair or dynamic division among live consumers (DataFusion `FairSpillPool`, `pool.rs:131-160`; DuckDB `TemporaryMemoryManager`)**: needs a registry of concurrent consumers and rebalancing; no requirement needs it (NFR-SIMP-001). Revisit with measurements.

---

## Q2. External sort for ORDER BY

### Decision
The `Sort` operator always feeds a `Sorter` with Q_op; there is **one code path**: when the rows fit, the sorter returns its arena in order and writes no file (`sort.rs:12-14`); otherwise it writes runs and merges them. Record key = order-preserving encoding of the sort keys followed by the row's sequence number; record value = the row in a lossless value encoding.

### Design
- **Key.** For each sort key `(e, desc)`: `key::encode(eval(e))` (`src/types/key.rs:134`); for a descending key, every byte of that key's encoding is complemented. Then `BE64(seq)`, `seq` = input row number within this run of the operator.
  - Order: `key::encode` gives the approved total order `total_cmp`, equal values equal bytes (`key.rs:3-10`), verified on 200 000 seeded pairs (`src/types/tests.rs:357-421`). `sort_cmp` is `total_cmp`, reversed for DESC (`src/query/expr/mod.rs:838-841`). So NULL sorts last ascending and first descending (group byte 0xF0, `key.rs:37-42`), as today (IS001 comment `ops.rs:919`).
  - DESC by complement is exact: encodings are self-delimiting (`key.rs:5-7`), hence prefix-free, so two distinct encodings first differ at a position inside both, and complementing reverses that byte comparison.
  - `seq` makes keys unique and reproduces the stable `sort_by` of today (`ops.rs:947`): equal keys keep input order. `sort_unstable` on unique keys is deterministic.
  - Collation: GQL ordering here is BR-GQL-002's total order; strings compare by UTF-8 bytes in `total_cmp` and in `key::encode` alike. No locale collation exists in lpg.
- **Value.** The row's slots, each with the record-encoding payload `put_value` (`src/types/record.rs:121-255`), which is lossless: integers exact, floats bit-exact (narrowed only when `f64::from(narrow).to_bits() == f.to_bits()`, `record.rs:142-151`), record field order kept (`record.rs:166-174`), paths, nodes, edges, temporal and spatial values included. T15 exposes `encode_value`/`decode_value` and a row codec (`varint width`, then each slot).
- **Sorter changes (T15).** (a) Key length field widened from `u16` to `u32` and the `MAX_KEY` check (`sort.rs:291-293`) applied only to index-build callers: sort keys of strings are unbounded. Heap entries charge their actual key length (today a fixed 1 088 B, `sort.rs:68-70`). (b) The arena grows by `Workspace::try_grow` up to Q_op instead of reserving the whole budget at `Sorter::new` (`sort.rs:257-284`), so a three-row sort reserves 128 KiB, not 64 MiB. (c) A record larger than the arena is written as a run of its own (the run writer already writes long records alone, `sort.rs:162-171`). (d) Cancellation: `tick()` per merged record; the in-memory `sort_unstable` is bounded by Q_op.
- **Output.** The merged stream is decoded row by row into batches of `BATCH`.
- **LIMIT / top-k.** Not applicable: `LIMIT` (GQ13) is rejected by the binder (`statements.rs:174-180`). When GQ13 is added, a bounded top-k heap in RAM (PostgreSQL `tuplesort_set_bound`, trained knowledge, UNVERIFIED line) is the reference; out of scope.

### References
- PostgreSQL `tuplesort.c` runs + merge over logical tapes (`src/backend/utils/sort/logtape.c:3-25`); lpg's sorter already follows it (`sort.rs:16-21`). PostgreSQL licence.
- DataFusion `ExternalSorter`: in-memory batches sorted and spilled, then a streaming merge of spill files (`physical-plan/src/sorts/sort.rs:418-470`). Apache-2.0.
- Memcomparable keys: lpg's own `key.rs` (studied `storekey`/`memcomparable`, `key.rs:20-22`).

### Rejected
- **Separate in-RAM path plus a spilled path**: two paths to prove equal; the sorter's in-memory mode already is the in-RAM path.
- **Comparator sort over decoded `Value`s**: decodes on every comparison; heap entries would hold `Value`s of unbounded size.
- **Fixed-width normalised key prefix with tie-break** (DuckDB-style, trained knowledge, UNVERIFIED file): needs a second comparison path for long strings.

---

## Q3. Spilling GROUP BY and DISTINCT

### Decision
- **Aggregate**: keep today's hash path in RAM (`ops.rs:783-821`). On the first refused `try_grow`, switch **permanently to sorted mode**: dump every in-memory group as a *continuation state*, then route every later input row to sorters; finish group by group from sorted input. Each accumulator is advanced over exactly the inputs of the in-RAM path, in the same order, so results are bit-identical.
- **Distinct**: keep the in-RAM seen set; on refusal, dump the seen keys as markers and process later rows by sorting; emit later first occurrences in input order.

### Aggregate design
- Groups gain `first_seq` (row number of the group's first row). `K` = `key::encode_all(kv)` as today (`ops.rs:792`); `kv` are the first row's values (`ops.rs:806`).
- **Spill point.** Write each group to sorter **B** as a *state record*: key `K ‖ 0x00 ‖ BE64(0)`, value `(kv, first_seq, serialised accumulators without their distinct sets)`. For each DISTINCT accumulator `i` of the group, write each seen value key `vk` to sorter **A** as a *marker*: key `K ‖ i ‖ vk ‖ BE64(0)`. Free the hash table.
- **After the spill point**, for each row (seq `n`):
  - to **B**, key `K ‖ 0x00 ‖ BE64(n)`, value `(kv, inputs of the non-DISTINCT aggregates)`;
  - to **A**, for each DISTINCT aggregate `i` with a non-NULL input `v` (NULLs are ignored, `aggregate.rs:104-106`): key `K ‖ i ‖ key::encode(v) ‖ BE64(n)`, value `v`.
- **End of input.** Merge **A**: within each `(K, i, vk)` keep only the first record; drop it if it is a marker (value already applied before the spill); otherwise write to **B** key `K ‖ (1 + i) ‖ BE64(n)`, value `v`. This reproduces `BTreeSet::insert` first-occurrence semantics (`aggregate.rs:107-113`).
- **Finish.** Merge **B** group by group: class 0x00 records come first (the state record at seq 0, then rows in seq order): the first one gives `kv` and `first_seq` (state record, or the group's first post-spill row), and the rows update the non-DISTINCT accumulators in seq order; then each class `1 + i` updates DISTINCT accumulator `i` in seq order. `finish()`, `post`, `HAVING` as today (`ops.rs:833-856`); the output row goes to sorter **C**, key `BE64(first_seq)`. Stream **C**: groups come out in first-appearance order, as the in-RAM `groups` vector (`ops.rs:781-784`).
- **Global aggregation** (no keys): one group, `K` empty; only DISTINCT sets or a large `MIN`/`MAX` value can trigger a spill; the empty-input row (`ops.rs:822-830`) cannot arise in sorted mode, since a spill needs a row.
- **Memory in sorted mode**: two sorters at a time (A and B, then B and C), Q_op/2 each; the finish holds one group's accumulators, without distinct sets.
- **Why it is exact.** Accumulators are independent. For a non-DISTINCT accumulator of group `g`, the in-RAM path applies `g`'s rows in seq order; sorted mode applies the pre-spill rows (inside the continuation state) and then the post-spill rows in seq order. For a DISTINCT accumulator, the in-RAM path applies the first occurrence of each new value key in seq order; sorted mode applies exactly the post-spill first occurrences whose key was not seen before the spill, in seq order. No two partial states are ever combined.

### Accumulator state serialisation (every function in the code)
State record value, per accumulator, fields of `Accumulator` (`aggregate.rs:55-66`), little-endian:

| Field | Encoding | Used by |
|---|---|---|
| `kind` | u8 | all (checked on decode) |
| `distinct` | u8 flag (the set is not serialised: its keys become markers in A) | all with DISTINCT |
| `count` | i64 | `COUNT(*)`, `COUNT`, all others (empty test, `AVG` divisor, Welford n) |
| `total` | tag u8 (Empty, Int, Float, Months, Nanos) + i64 / f64 bits / i64 / i128 | `SUM` |
| `float_sum`, `mean`, `m2` | three f64 as `to_bits` | `AVG` (`float_sum`), `STDDEV_SAMP`, `STDDEV_POP` (Welford `mean`, `m2`) |
| `best` | flag + value codec | `MIN`, `MAX` |

`COLLECT_LIST` and percentiles do not exist (`aggregate.rs:17`); nothing else to serialise.

### Distinct design
- Before the spill point: today's behaviour (emit first occurrences as they come, `ops.rs:885-905`).
- At the spill point: write each seen key `K` to sorter **A** as a marker `K ‖ BE64(0)`; free the set.
- After it: each row goes to **A**, key `K ‖ BE64(n)`, value = the row; no row is emitted.
- End of input: merge **A**; per `K`, take the first record, drop it if a marker, else write it to sorter **B**, key `BE64(n)`. Stream **B**. The overall output sequence equals the in-RAM one: pre-spill first occurrences were already emitted in order, post-spill first occurrences follow in input order.

### References
- PostgreSQL hashagg spill mode advances states only for groups already in the table and spills tuples of new groups (`nodeAgg.c:197-227`), and states that growing transition states can exceed `hash_mem` (`nodeAgg.c:222-227`); DISTINCT aggregates are computed by sorting their inputs and are not supported in hashed aggregation (`nodeAgg.c:33-39, 4318-4324`; planner `src/backend/optimizer/plan/planner.c:4148-4158`). PostgreSQL licence. **Adopted:** raw-input spilling (no state merge) and DISTINCT by sorting.
- DataFusion drains buffered groups as intermediate state sorted by group key, then replays all spill files through a clustered final aggregation that merges states (`physical-plan/src/aggregates/spill.rs:41-48`). Apache-2.0. **Adopted:** sorted replay; **not adopted:** state merging.
- DuckDB radix-partitioned hash table that goes external (`radix_ht_sink.cpp:294-345`). MIT. Studied.

### Rejected
- **Merging partial states** (DataFusion, DuckDB): `SUM`/`AVG` float totals and Welford's `mean`/`m2` (`aggregate.rs:131-141`) depend on update order; merged partials give different bits than the in-RAM path.
- **PostgreSQL spill mode as is** (existing groups keep absorbing): DISTINCT sets and `MIN`/`MAX` values of in-memory groups would keep growing after the spill point, past the quota (PostgreSQL accepts this, `nodeAgg.c:222-227`; UQ1 does not).
- **Recursive hash partitioning** (PostgreSQL `HASHAGG_MIN/MAX_PARTITIONS`, `nodeAgg.c:293-300`): more file and recursion logic; the sorter already exists.
- **Grace-partitioned Distinct**: same reason.

---

## Q4. Bulk writes and every other unbounded buffer

### Decision
Two primitives, both in `storage::spill` on SC-D12 files (T15):
- **`RowSpool`**: append-only FIFO of rows; rows stay in RAM up to its workspace, then the spool writes them (and every later row) to a spill file; reading returns them in append order. One block buffer while reading.
- **`SpillMap`**: ordered byte map for point lookups with "newest wins": in-memory `BTreeMap` up to its workspace, then frozen as a sorted run (SC-D12 `RunWriter`, binary-search point lookup), runs compacted when more than 8 exist (SC-D2's run layout and compaction rule).

| Buffer (§0) | Design |
|---|---|
| 4 Write input rows | `RowSpool`; apply reads it back in order. Rows of one statement are still read entirely before the first write (Eager semantics, `src/query/exec/mod.rs:27-30`). |
| 5 Write output | Apply all rows, appending each output row to an output `RowSpool`, then run the closed-type check, then stream the output spool. The check still precedes the first returned row (today's semantics, `write.rs:404-411`). |
| 6 Write `written` | `RowSpool` of element values, read back by `check_closed` in write order with duplicates, as today (`write.rs:346-350`); identical error choice. Becomes charged. |
| 10 Algorithm rows | `Run::emit` appends to a `RowSpool`; the result stream reads it (Q5). |
| 11 Algorithm write-back | Iterate `(ids, values)` from the disk projection's `ids` array and the state array without building `pairs` (`algo/mod.rs:831`); `written` as row 6. Writes themselves go to the write set, which spills under SC-D2 (T11). |
| 12 Import `map`, `skipped`, `unique` | One `SpillMap` each, keyed by the encoded `(space, id)` or index prefix. Lookup before insert, as today, so the first occurrence still wins and duplicates are reported in input order; edge endpoints resolve by point lookup in input order, so element identifiers are drawn in the same order as today. |
| 13 Link-prediction functions | Q5 class A*. |

### References
- PostgreSQL `BufFile` FIFO temporary files with one buffer (`buffile.c:4-20, 104`); PostgreSQL reorder-buffer per-transaction spill and replay in order (SC-D2). PostgreSQL licence.
- SC-D2 write-set runs with point lookup newest-to-oldest and compaction above 8 runs (`storage-core-design.md`, D2 "Reads-own-writes").
- Neo4j `Eager` (cited at `src/query/exec/mod.rs:27-30`): behaviour only.

### Rejected
- **Re-running the write operator's child instead of spooling its input**: writes are not idempotent and procedures may not be deterministic.
- **Writing and returning rows before the closed-type check**: a client could receive rows of a statement that then fails with G2000; changes today's semantics.
- **Sorting import edges by endpoint for a merge join with the id map**: edges would be written in another order, so element identifiers would differ from today's result.

---

## Q5. Disk-based algorithm projection and the 97 entries

### Decision
1. The projection is built once per run from the transaction snapshot into **typed block-array files in `<db>/tmp/`**, with the same contents and the same element order as today's in-RAM arrays, using only streaming cursors and external sorts. RAM for the projection is O(workers × one block buffer), independent of N and E.
2. It is read with **positioned reads through the storage abstraction**, one private block buffer per iterator, no shared cache (pattern 5).
3. **Per-node algorithm state stays in RAM, charged to the cap** (semi-external model, pattern 4). Paged state arrays are rejected (below).
4. Derived edge-sized graphs (`Net`, `Simple`, sorted adjacency copies) are built on disk with the same builder. Edge-sized mutable algorithm state (flow residuals, petgraph graph copies) and dense N² structures stay in RAM: those entries are **class C, bounded by RAM**, listed with their bound.
5. I/O errors inside petgraph iterators are recorded in a **sticky error** and fail the run before any result is returned.

### 5.1 File layout (`BlockArray<T>`)
- Fixed 4 096-byte blocks: payload 4 088 bytes (511 `u64`/`f64` or 1 022 `u32`), then CRC-32C (u32) and 4 bytes zero. Element `i` is in block `i / per_block`. A CRC failure fails the statement (SC-D12 rule). Files named `proj-<n>-<array>`, removed on drop, cleared at open (SC-D12).
- Arrays of one projection (same names as `Projection`, `projection.rs:160-185`):

| Array | Length | Type |
|---|---|---|
| `ids` (dense → element id, ascending) | n | u64 |
| `fwd.row`, `rev.row` | n + 1 | u64 |
| `fwd.col`, `rev.col` | m | u32 if n < 2³², else u64 (`Any::Small/Large`, `projection.rs:188-192`) |
| `edge_ids` (by forward position) | m | u64 |
| `rev_slot` (forward position of each reverse entry) | m | u64 |
| edge property `p`, forward order **and** reverse order | m each | f64 |
| `edge_types` (forward order, if requested) | m | u64 |
| node property `p` | n | f64 |
| labels (`row`, `col`), vectors (`row`, `val`) | n + 1, total | u64, u64/f64 |

Edge properties are stored in both orders so that incoming weighted traversal reads sequentially, as Kùzu keeps rel properties per direction (`/tmp/kuzu/src/include/storage/table/rel_table.h:177-187`, `directedRelData`).

### 5.2 Build from the snapshot (no RAM proportional to N or E)
Inputs are read by SC-D9 cursors in bulk mode (ring, SC-D10); intervals join the read set as today (TS-25 Projection).
1. **Nodes** (node tree, id order): filter labels; dense index = running count; append `ids`, node property arrays, labels and vectors sequentially (same rules as `projection.rs:265-320`).
2. **Adjacency** (tree order `(node, dir, type, nbr, edge)`): filter types; resolve `node` → dense by merging with the `ids` stream (both in id order); drop entries whose node is not projected; push `(nbr, dir, seq, dense_u, edge, type)` to a sorter keyed `nbr ‖ seq`.
3. **Neighbour resolution**: merge the sorted stream with `ids` → `dense_w`, drop unprojected neighbours; push to a sorter keyed `dir ‖ seq`. Merging back by `seq` reproduces today's row order exactly (fill order of `projection.rs:351-374`).
4. **CSR write**: stream OUT entries then IN entries in `seq` order; write `col`, `edge_ids`, `edge_types`, and `row` offsets (nodes with no entry get repeated offsets, `projection.rs:376-380`). Check `|fwd| = |rev|` (`projection.rs:381-383`).
5. **`rev_slot` and edge properties**: push forward entries `(edge, fwd_pos)` and reverse entries `(edge, rev_pos)` to sorters keyed by edge id; merge them with the edge tree read in id order (`projection.rs:322-338` today uses an in-RAM `edge_values` vector) → forward property values to a sorter keyed `fwd_pos`, and `(rev_pos, fwd_pos, values)` to a sorter keyed `rev_pos`; write `rev_slot`, forward and reverse property arrays. A reverse entry without a forward entry is the corruption error of `projection.rs:393-397`.
- RAM: the sorters' workspaces (Q_op each, at most two alive) and one block buffer per array being written.
- **Equality invariant (tested):** every array equals, element for element, the array today's `build` returns for the same snapshot and `Spec`. Today's builder is kept under `#[cfg(test)]` as the oracle.

### 5.3 Reading and the petgraph traits
- `DiskProjection<I>` replaces `Projection<I>`; the 97 entries already reach it through petgraph's visit traits (`projection.rs:640-927`) and accessors (`out`, `inc`, `dense`, `edge_id`, `edge_prop`, `labels_of`). About 100 direct field uses (`p.fwd.row`, `p.ids[..]`, `p.edge_props[..]`, counted by grep in §5.6's files) move to accessors.
- `Adj`/`Side`/`Edges` iterators own `&'a DiskProjection` plus a fixed inline buffer (512 entries) refilled by `read_at` from the row and col files; `Edge` owns its weight value and returns `&self.weight` (the trait needs `&f64`, `EdgeRef::weight`). No heap allocation per `neighbors()` call. `StorageFile` is `Send + Sync` with `read_at(&self)` (`src/storage/mod.rs:210-218`), so workers share the projection without locks.
- `Visitable::visit_map` keeps `Visited(Vec<bool>)` (node state, charged in T22).
- **Sticky error.** A read or CRC failure inside an iterator stores the first error in a `OnceLock<Error>` on the projection and ends the iterator. `Sched` checks it before every block (with the status check, `src/algo/sched.rs` "Cancellation"), and `invoke` checks it after the entry returns, before any row is returned or written (`algo/mod.rs:742-775`). Same pattern as `core::io::Write::write_fmt`'s adapter, which keeps the I/O error behind an infallible `fmt::Write` and returns it at the end (Rust 1.100.1 `library/core/src/io/write.rs:381-417`, MIT/Apache-2.0).

### 5.4 Derived graphs on disk (same builder)
A generic **`CsrBuilder`**: input = stream of `(u, v, payload)` with a sequence number; options = both directions, drop self-loops, dedupe, merge weights by sum; output = `row`/`col`/payload block arrays, built by one external sort keyed `u ‖ v ‖ seq`.
- `Simple` (`kernels.rs:498-585`): sorted, deduplicated, no self-loops; oriented or both directions.
- `Net` (`community.rs:229-289`): undirected, self-loop weight kept per node, duplicates merged. Weights are summed in `seq` order, which equals today's push order into each list followed by the stable sort (`community.rs:238-262`), so `w`, `k` and `two_m` are bit-identical. `Net::aggregate` (`community.rs:309-330`) uses the same builder for each level.
- Sorted target lists (`kernels::targets`, `components.rs:648-650`, `cycles.rs:303`, `trees.rs:251` `sorted_out`, `traversal.rs:627` `side`): read from a derived sorted CSR instead of a per-node `Vec`, which also removes O(max degree) buffers.
- Per-node `intersect_count` of two slices (`kernels.rs:587`) becomes a merge of two streaming iterators.

### 5.5 Node state stays in RAM (decision b)
- **Chosen:** every O(N) state array (visited maps, distances, ranks, labels, colours, per-worker arrays) stays a `Vec`, reserved through `Mem` (`src/algo/mem.rs`). A run needs `c_alg × N` bytes (c_alg per entry, recorded by T22), plus `workers × c_worker × N` for per-worker arrays. When the reservation is refused the run fails with 51N72/51N73 (FR-LIM-001), before computing.
- **Worker reduction.** Before starting, `Sched` reserves per-worker state for `k = concurrency` workers, decreasing `k` down to 1 while the reservation is refused. Results do not change, because TS-25 guarantees equal results at every `concurrency` (block size depends on n only, `sched.rs:3-14`).
- **Why not paged state arrays:** (1) the access pattern is random by neighbour index, so a paged array that does not fit costs a random block read per edge visit; (2) every entry indexes state with `vec[v]` inside hot loops (17 files under `src/algo/`), so paging means rewriting all 97 entries with fallible accessors; (3) state allocated inside petgraph functions (`dijkstra`, `astar`, `tarjan_scc`, `dsatur_coloring`, …) cannot be paged at all; (4) the reference for disk-based projections, Kùzu, keeps per-node state in memory and fails when the pool is full (pattern 4), and even keeps an in-memory graph copy for Louvain (`/tmp/kuzu/extension/algo/src/function/louvain.cpp:109, 130`).
- **Why not full external processing (GraphChi PSW, X-Stream):** they require recasting algorithms as vertex- or edge-centric programs (trained knowledge, UNVERIFIED); DFS-based entries (SCC, biconnected components, dominators, matching, isomorphism, cliques) do not fit that model.

### 5.6 Classification of the 97 entries
Classes:
- **A** — RAM independent of graph size (bounded by call arguments or by a constant number of cursors). Runs at any graph size. A* = after a streaming rewrite.
- **B** — projection on disk; per-node state O(N) in RAM. Runs when the edges exceed RAM, as long as `c_alg × N` fits the cap.
- **B\*** — B after a stated rewrite that removes an O(E) or O(N²) RAM structure.
- **C** — needs RAM beyond node state (O(E) mutable state, an in-RAM petgraph graph, or a dense N² structure). **Cannot run when its bound exceeds the cap**; fails with 51N72 before computing (T22 pre-check).

Every class-B/B\*/C entry also needs the accessor change of §5.3 and spooled output (Q4). "Evidence" cites the allocation that decides the class.

| ID | Entry | Class | State / bound and required change | Evidence |
|---|---|---|---|---|
| 001 | BFS | B | visited, queue; one result row holding the visit list (O(N) value) | `kernels.rs:335-345` |
| 002 | DFS | B | visited, stack; one row with the list | `kernels.rs:413-421` |
| 003 | Neighbourhood at hop | B | `known` O(N), levels | `traversal.rs:403-418` |
| 004 | Path expansion / subgraph | B\* / C | `path.expand`: replace edge flags `used: vec![false; m]` by the set of edges on the current path (≤ maxHops); `subgraph_nodes`: B; **`subgraph_all`: C**, one result row whose relationship list can hold all E edges (MAGE's result shape) plus `taken` O(E) | `traversal.rs:766, 815, 900-920` |
| 006 | Random walk | B | walks streamed to the spool | `traversal.rs:941-1007` |
| 007 | Topological sort | B | in-degrees O(N) | `kernels.rs:454-468` |
| 008 | Ancestors / descendants | B | `seen` O(N); one row with an O(N) list | `traversal.rs:1085-1107` |
| 009 | Reachability | B | petgraph `has_path_connecting`, visit map O(N) | `traversal.rs:1122` |
| 011 | Dominators | B\* | petgraph `simple_fast` O(N); dominance-frontier lists `Vec<Vec<usize>>` (Σ\|DF\| can exceed N) → pairs `(runner, v)` to a sorter keyed `runner ‖ seq`, read back per node | `traversal.rs:1142-1188` |
| 013 | Unweighted shortest paths | B | `bfs_tree` O(N) per source, sources sequential, rows spooled | `paths.rs:471-530` |
| 014 | Dijkstra | B | `Tree` O(N), heap | `kernels.rs:235-330`, `paths.rs:545-590` |
| 015 | Bidirectional Dijkstra | B | two visit arrays, heaps O(N) | `paths.rs:616-630` |
| 018 | A* | B | petgraph `astar` (score map O(N)); lat/lon read from disk node arrays | `paths.rs:719-751` |
| 019 | Bellman-Ford | B | round arrays O(N) | `paths.rs:760-768` |
| 020 | Negative-cycle detection | B | petgraph `find_negative_cycle` O(N) | `paths.rs:958` |
| 021 | SPFA | B | petgraph `spfa` O(N) | `paths.rs:989` |
| 023 | Delta-stepping | B | distances, buckets O(N) | `paths.rs:1023-1100` |
| 024 | Johnson | B\* | today collects every source's distance array (n² f64 reserved, `paths.rs:1131-1146`) → each block writes its rows to its own spool, spools concatenated in block order (`Sched::map_spooled`) | `paths.rs:1121-1150` |
| 025 | Floyd-Warshall | **C** | petgraph returns `HashMap<(N, N), K>`: ≈ (2·sizeof(I) + 8)·N² bytes plus hash overhead | `paths.rs:1211`; petgraph 0.8.3 `src/algo/floyd_warshall.rs:91-94` |
| 026 | Seidel | **C** | `DMatrix<u64>` k×k (three of them) per component + result map: ≈ 24·k² B, k = largest component | `paths.rs:1261-1316` |
| 027 | All-pairs shortest distances | B\* | same as 024 (n² f64 reserved today, `paths.rs:1346-1362`) → `Sched::map_spooled` | `paths.rs:1342-1374` |
| 028 | All shortest paths between nodes | B | Dijkstra tree O(N); predecessors computed per node from incoming edges | `paths.rs:1386-1441` |
| 029 | Yen's k shortest paths | B\* | `removed_edges: vec![false; m]` per spur → set of removed edges (≤ k × path length) | `paths.rs:1556-1592` |
| 030 | k-th shortest path length | B | petgraph `k_shortest_path`: counter O(N) + score map | `paths.rs:1717`; petgraph `src/algo/k_shortest_path.rs` (counter `vec![0; node_count]`) |
| 031 | All simple paths | B | visited O(N), DFS stack ≤ N; output spooled | `paths.rs:1745-1886` |
| 032 | DAG longest path | B | O(N) arrays | `paths.rs:1928-1965` |
| 034 | Degree centrality | B | values O(N) (8 B/node) | `centrality.rs:260-262` |
| 035 | Betweenness | B\* | per worker `sigma`, `delta`, `dist`, `settled` O(N) and **`preds: Vec<Vec<usize>>` O(E)** → recompute predecessors over incoming edges (`dist[v] + c == dist[w]`, v settled before w); proof obligation: bit-identical deltas (outer accumulation order unchanged) | `centrality.rs:328-332` |
| 038 | Closeness | B | per-source distance array per worker | `centrality.rs:520-541` |
| 039 | Harmonic | B | same | `centrality.rs:520-570` |
| 040 | Eigenvector | B | O(N) state | `pagerank.rs:374-458` |
| 041 | Katz | B | five O(N) arrays | `centrality.rs:592-596` |
| 042 | PageRank | B | `degree`, `prev`, `next`, `values` O(N) | `pagerank.rs:214-222` |
| 043 | Personalised PageRank | B | as 042 | `pagerank.rs:177-230` |
| 044 | ArticleRank | B | as 042 | `pagerank.rs:169` |
| 045 | HITS | B | `auth`, `hub` O(N) | `centrality.rs:665-666` |
| 059 | CELF | B | `single`, `seen` O(N) | `centrality.rs:808-835` |
| 061 | Louvain | B\* | `Net` O(E) in RAM, uncharged → disk `Net` and disk aggregated levels; partition and totals O(N) | `community.rs:239, 309-330, 986` |
| 062 | Leiden | B\* | as 061; refinement member lists O(N) | `community.rs:1041-1137` |
| 063 | Label propagation | B\* | disk `Net` | `community.rs:1305` |
| 064 | SLLPA | B\* | disk `Net`; `memory` n × maxIterations | `community.rs:1458-1466` |
| 065 | Modularity optimisation | B\* | disk `Net` | `community.rs:1275` |
| 076 | Spectral clustering | **C** | reserves 3·N²·8 + N·e·8 B (dense `DMatrix<f64>` n×n) | `clustering.rs:1012-1013` |
| 077 | Balanced-cut clustering | **C** | same function as 076 | `clustering.rs:934-1013` |
| 078 | Approximate maximum k-cut | B\* | disk `Net`; partition and versions O(N) | `community.rs:1620-1761` |
| 080 | K-means | B | points n×d `f64` + assignment O(N) | `clustering.rs:212, 324` |
| 081 | HDBSCAN | B | points n×d, core distances and Prim arrays O(N); time O(N²·d) | `clustering.rs:599-729` |
| 082 | Partition quality | B | counts per community ≤ N | `community.rs:1865-1888` |
| 083 | WCC | B | `labels`, `next` O(N) | `components.rs:324-328` |
| 084 | Connected components | B | petgraph `UnionFind` O(N) | `components.rs:432-441` |
| 085 | SCC | B | petgraph `tarjan_scc` O(N) + component lists O(N) | `components.rs:461` |
| 086 | Condensation | B\* | component successor lists `Vec<Vec<usize>>` up to O(E) → component edges deduplicated through a sorter | `components.rs:496-529` |
| 089 | Biconnected components | **C** | edge stack and per-component edge lists O(E) (Hopcroft–Tarjan), result rows each holding a component's edges; ≈ 16·E B | `components.rs:541-620` |
| 090 | Articulation points | B\* | `low_link` arrays O(N); its adjacency copy `adj: Vec<Vec<usize>>` O(E) → derived sorted CSR on disk | `components.rs:638-650, 704-710` |
| 091 | Bridges | B\* | as 090 | `components.rs:768-789` |
| 093 | k-core | B | `degree`, `core` O(N) | `components.rs:807-813` |
| 105 | Node similarity | B | `admitted` O(N), top-k lists O(N·topK); time up to O(N²) | `similarity.rs:444-578` |
| 106 | KNN | B | lists n×k, old/new samples n×(k·ρ) | `similarity.rs:766-833` |
| 107 | Vector similarity functions | A | argument lists only | `functions.rs:171-230` |
| 112 | Adamic-Adar | A\* | two neighbour `BTreeSet`s O(degree) → k-way merge of the sorted `(node, dir, type)` adjacency sub-ranges (each sorted by neighbour); degrees by counting | `functions.rs:373-470` |
| 113 | Common neighbours | A\* | as 112 | same |
| 114 | Preferential attachment | A\* | degrees by counting | same |
| 115 | Resource allocation | A\* | as 112 | same |
| 116 | Same community | A | two property reads | `functions.rs:480` |
| 117 | Total neighbours | A\* | as 112 | same |
| 120 | Triangle count / listing | B\* | disk `Simple` + counts O(N); streaming intersections | `measures.rs:188-300` |
| 121 | Clustering coefficient | B\* | disk `Simple` + `lcc` O(N) | `measures.rs:306-318` |
| 123 | Eccentricity etc. | B | per-source distances per worker (4·N f64 reserved) | `measures.rs:375-385` |
| 128 | Girth | B | `depth`, `tree` O(N) | `measures.rs:420-481` |
| 143 | Laplacian matrix | **C** | dense `DMatrix<f64>` n×n: 8·N² B | `measures.rs:497-500` |
| 147 | Minimum spanning tree | B | Prim arrays O(N); `sorted_out` from derived sorted CSR | `trees.rs:251-267` |
| 149 | k-spanning tree | B | MST + child lists (N − 1 entries) | `trees.rs:366-387` |
| 151 | Number of spanning trees | **C** | `i64` matrix k×k per component: 8·k² B | `trees.rs:577-600` |
| 153 | Steiner tree | B | `state`, `next` O(N) | `trees.rs:648-666` |
| 154 | Prize-collecting Steiner tree | **C** | edge list `&[(usize, usize, f64)]` O(E) and adjacency lists for the Goemans–Williamson growth: ≈ 24·E B + lists | `trees.rs:883, 1044` |
| 155 | Maximum flow | **C** | residual network arcs O(E) mutable (push-relabel); reserve formula at `flow.rs:417` | `flow.rs:198-262, 318-336` |
| 157 | Minimum-cost flow | **C** | same network O(E); reserve at `flow.rs:543` | `flow.rs:442-543` |
| 161 | Maximum matching | **C** | petgraph `UnGraph` copy: n·64 + m·48 B reserved | `matching.rs:274-314` |
| 163 | Bipartite matching | B\* | disk `Simple` + colour/matched/visited O(N) | `matching.rs:342-418` |
| 169 | Maximal cliques | B\* | disk `Simple`; Bron–Kerbosch sets ≤ max degree per level; output spooled | `matching.rs:435-520` |
| 171 | Clique counting | B\* | disk `Simple`; counts per node per size O(N·ω) | `matching.rs:552-567` |
| 173 | Greedy colouring | B\* / C | disk `Simple`, colours O(N); **strategy `saturation_largest_first`: C** (`distinct: Vec<BTreeSet>` up to O(E)) | `matching.rs:601-818` |
| 174 | DSatur | **C** | petgraph `dsatur_coloring`: `adj_color_map = vec![HashSet::new(); n]`, Σ ≤ O(E) | petgraph 0.8.3 `src/algo/coloring.rs:71-74` |
| 176 | K-1 colouring | B\* | disk undirected `Simple` + colours O(N) | `matching.rs:870-930` |
| 177 | Greedy feedback arc set | **C** | petgraph `DiGraph` copy: n·128 + m·96 B reserved | `matching.rs:959-980` |
| 178 | Set cover | A | argument lists (64 B per pair) | `matching.rs:1004-1030` |
| 180 | Cycles (MAGE) | **C** | non-tree edge set and pair map O(E) | `cycles.rs:214-260` |
| 181 | Simple-cycle enumeration | B\* | successor copy `succ` O(E) → derived sorted CSR; `blocked`, `is_pred` O(N) | `cycles.rs:299-320` |
| 187 | Travelling salesman | A | k×k distances, k = number of argument points: 16·k² B | `cycles.rs:395-426` |
| 188 | Vehicle routing | **C** | n×n distances over all projected nodes: 16·N² B | `cycles.rs:735-752` |
| 189 | Graph isomorphism | **C** | petgraph `DiGraph`/`UnGraph` copies of both graphs O(N + E) | `structure.rs:176-226` |
| 190 | Subgraph isomorphism | **C** | same | same |
| 194 | Bipartiteness | B | colours O(N) | `structure.rs:242-276` |
| 203 | Tournament tests | B\* | edge multiset `counted` O(E) → sorter of `(min, max, dir)`; scores O(N) | `structure.rs:150-175, 297-302` |
| 204 | Degree-sequence realisability | A | argument list (16 B per degree) | `structure.rs:338-346` |
| 205 | Transitive closure | **C** | petgraph `List` copy + closure up to N² entries | `structure.rs:388-424` |
| 206 | Transitive reduction | **C** | same | same |

**Counts:** A 10 (of which A\* 5: 112, 113, 114, 115, 117); B 44; B\* 24; C 19. Two entries are mixed and counted by their main procedure: 004 (B\*, with `gds.pathSubgraphAll` C) and 173 (B\*, with strategy `saturation_largest_first` C).

**Honest statement.** After this sprint:
- 10 entries run at any graph size.
- 68 entries (B, B\*) run on graphs whose edges are larger than RAM, but need per-node state in RAM: they fail with 51N72 when `c_alg × N` (plus per-worker state at one worker) exceeds the cap. They do not run on graphs whose *node state* exceeds RAM.
- 19 entries (C) stay bounded by RAM by the stated bound: five dense-matrix entries (026, 076, 077, 143, 151), four other N² entries (025, 188, 205, 206), and ten entries with O(E) mutable state or an in-RAM petgraph graph (089, 154, 155, 157, 161, 174, 177, 180, 189, 190). Removing their bound needs new algorithms (out-of-core flow, matching, isomorphism) or dropping petgraph functions, which no reference in the inventory provides.
- Today's code also allocates O(N) state that is not charged (e.g. `vec![false; n]` at `paths.rs:627`, `traversal.rs:1144-1154`, `centrality.rs:328-332`; `Net` at `community.rs:239-240`; petgraph-internal maps). T22 charges all of it; otherwise the RAM-bound check cannot pass.

### References
- Kùzu `OnDiskGraph`: neighbours scanned from storage per thread in vector-sized chunks (`/tmp/kuzu/src/include/graph/on_disk_graph.h`, classes `OnDiskGraphNbrScanState`, `OnDiskGraph`); per-node arrays sized by `getMaxOffsetMap` and allocated from the buffer pool as non-evictable memory (`gds_frontier.cpp:105-110`; `memory_manager.cpp:55-66`); Louvain copies the graph into an `InMemGraph` (`louvain.cpp:109, 130`); rel properties stored per direction (`rel_table.h:177-187`). MIT. **Adopted:** adjacency on disk read in chunks, node state in RAM charged to the pool, properties per direction. **Not adopted:** reading the stored trees directly (TS-25 rejects it: random I/O per hop, read-set growth, element ids not dense).
- PostgreSQL `BufFile` private buffer (`buffile.c:104`). PostgreSQL licence. **Adopted:** private block buffer, no shared cache.
- petgraph 0.8.3 `Csr` layout (already copied with notice, `projection.rs:34-63`). MIT.
- Rust core `write_fmt` adapter (sticky error), `library/core/src/io/write.rs:381-417`. MIT/Apache-2.0. Pattern only.
- GDS: in-memory projections by design (TS-25 evidence, D-GDS). Negative reference for disk projections.

### Rejected
- **Reading the projection through the buffer pool** (Kùzu reads its CSR through its buffer manager): lpg's pool maps one data file's page numbers, with page LSNs, dirty state and WAL-before-data (`pool.rs:22-26, 53-92`); adding a second file namespace changes the hottest path of all storage for read-only temporary data.
- **A dedicated shared block cache for projections**: no measured need (no timing this sprint, UQ4); can be added after a laboratory measurement.
- **Keeping an in-RAM projection when it fits, disk otherwise**: two implementations of every accessor and trait to keep equal.
- **id → dense mapping by an in-RAM hash map** (O(N) RAM) or **by binary search in `ids` per adjacency entry** (2·E·log N random reads): two external sorts do it with sequential I/O.
- **Paged per-node state** and **full external vertex-centric processing**: §5.5.
- **mmap of the projection files**: needs `unsafe` (forbidden).

---

## Q6. Determinism and parallelism with a disk projection

### Decision
No change to the scheduler's rules: blocks of `max(1, min(4096, ceil(n/64)))` node indexes taken in order, per-block results merged in block order, synchronous rounds, `ChaCha8Rng` streams per block (`sched.rs:1-30`; TS-25). The disk projection is read-only after its build and holds no mutable cache, so concurrent reads cannot influence results.

### Design
- **Same input as today.** Dense indexes are ranks in element-id order; row order and forward positions are reproduced by the `seq` sort keys (§5.2); derived graphs sum weights in today's order (§5.4). Hence every entry sees exactly today's arrays, and FR-ALG-006's guarantee "equal results whatever `concurrency` is" and today's oracle values carry over unchanged.
- **Workers** share `&DiskProjection` (`Sync`); each iterator owns its buffer. Per-worker state arrays are reserved before the run; the worker count may drop when the reservation is refused (§5.5), which does not change results.
- **Spooled block outputs** (`Sched::map_spooled`, 024, 027): each block writes its rows to a spool named by block index; the result reads the spools in block order, so row order is independent of completion order.
- **Errors**: the sticky error and the status check stop every worker at the next block (today's cancellation rule); no partial result is returned or written.
- **Build** is single-threaded (cursor order defines `seq`).

### References
- lpg TS-25 Parallelism, Randomness, Determinism; Kùzu's morsel dispatch (already cited, `sched.rs:9-11`).

### Rejected
- **Parallel projection build**: order of `seq` would depend on scheduling; no requirement on build time.

---

## Q7. Tests

All tests run with graph data in `/tmp/lpgram/<run>` (tmpfs is acceptable: they check results and process memory, not durability or timing; CLAUDE.md), each test as small as its assertions need, with seeded randomness (`ChaCha8Rng`; no new dev-dependency). Spill is forced with the Q_op override (Q1).

| Path | Proof of correctness |
|---|---|
| Row codec | Round trip of every `Value` variant, including −0.0, NaN bit patterns, subnormals, `i64::MIN`, nested lists and records (field order), paths, zoned date-times, points. |
| Sort key | For 200 000 seeded value pairs per direction, byte order of the encoded key (with complement for DESC) equals `sort_cmp`; ties broken by `seq`. |
| Sorter changes | Keys > 1 024 B and > 65 535 B sort correctly; a record larger than the arena; incremental reservation never exceeds Q_op (accountant); existing sort and index-build tests unchanged. |
| ORDER BY | Differential: each query run with Q_op = ∞ and with Q_op = minimum; results compared row by row (`==` on bits for floats). Inputs: all value types, NULLs, duplicates, ASC/DESC mixes, multi-key, strings of 100 KiB, under `Apply` (reset per row). |
| GROUP BY | Same differential for every `AggKind` × DISTINCT, with: groups ≫ quota; one global group with `COUNT(DISTINCT)` over ≫ quota values; float inputs ordered to expose rounding (e.g. 1e16, 1, −1e16 sequences) for `SUM`, `AVG`, `STDDEV_*`; `SUM` overflow widening (ID095) across the spill point; `MIN`/`MAX` of large values; `HAVING` and post items; spill forced at row 1, mid-input and last row. Output order equals first-appearance order. |
| DISTINCT | Differential, spill at several points; output sequence equal. |
| Write operators | `SET`/`INSERT`/`REMOVE` over rows ≫ quota give the same graph state, counters and output as the unspilled run; a closed-graph-type violation after the spill point fails with the same G2000 message and returns no row. |
| Import | Transactional import with duplicate ids and unique-constraint collisions across the spill point: same report (same records, same order) and same element ids as unspilled. |
| Spill hygiene | After success, error, cancellation (25N14) and abort, `tmp/` holds no file of the statement; ENOSPC from the fault storage fails the statement with the storage-full GQLSTATUS and aborts the transaction; a flipped byte in a spill file fails the statement and leaves the database usable. |
| Projection | Random graphs (labels, types, parallel edges, self-loops, every orientation, edge and node properties, vectors, labels): every disk array equals the test-only in-RAM builder's array. |
| Derived graphs | Disk `Simple`, `Net` (all levels) and sorted CSRs equal today's in-RAM structures, bit for bit. |
| Entries | The existing algorithm suites (`src/algo/tests*.rs`, oracles of TS-25 Verification) pass unchanged over the disk projection, at `concurrency` 1 and 4; a sample of entries per class also runs with a cap smaller than the projection. |
| Rewrites (B\*) | Each rewritten entry gives results equal to the pre-rewrite code on the suites and on seeded random graphs (035 bit-identical deltas; 024/027 row order). |
| Sticky error | Fault storage fails a projection read mid-run: the statement fails, no row is returned, no write-back stays. |
| Class C | An entry whose bound exceeds the cap fails with 51N72 before computing. |
| RAM bound (UQ4) | Extends T14: ORDER BY, GROUP BY (N groups), DISTINCT and `SET` over N and 4N rows with N ≫ cap; PageRank and WCC on fixed N with E and 4E edges, E ≫ cap. Asserts: accountant peak ≤ cap; process peak heap (`allocation-counter`, `Cargo.toml` dev-dependency) and `VmHWM` at 4× differ from 1× by at most a recorded tolerance; for algorithms, the node-state reservation equals T22's `c_alg × N`. Peak space in `/tmp/lpgram` (data + `tmp/` spill) measured and reported. |

---

## Implementation tasks (continuing after T14)

Every task records its reference study and copies in `rmp` (CLAUDE.md), and runs only the tests of its impact radius. Spec changes are listed at the end for merging into S1/S2; no separate spec task.

### T15. Operator workspace and spill primitives
- **Need:** a quota-bounded, refusal-driven workspace and the shared spill primitives every later task uses.
- **Files:** `src/query/exec/mod.rs` (`Workspace` beside `Held`), `src/storage/sort.rs` (u32 key length, `MAX_KEY` only for index callers, incremental reservation, long records, `Arc` ownership), `src/storage/spill.rs` (from T1: `RowSpool`, `SpillMap`), `src/types/record.rs` (`encode_value`/`decode_value`, row codec), `src/types/key.rs` (DESC complement helper), `src/storage/engine.rs` (Q_op, test override).
- **Requirement:** new FR-LIM-008 (S1), FR-LIM-003, FR-REC-007.
- **Approach:** Q1; Q2 "Sorter changes"; Q4 primitives.
- **Acceptance:** Q7 rows "Row codec", "Sort key", "Sorter changes", "Spill hygiene" (for the primitives); `RowSpool` returns rows in append order across the RAM/file boundary; `SpillMap` lookups equal a `BTreeMap` model over seeded operation sequences with 1–20 runs; the accountant never exceeds Q_op per workspace; existing sort, index-build and fast-load tests pass.
- **Deps:** T1. Proposed synergy: T11 builds its write-set runs on `SpillMap` (adds T15 → T11).

### T16. External sort operator
- **Files:** `src/query/exec/ops.rs` (`Sort`).
- **Requirement:** FR-LIM-008.
- **Approach:** Q2.
- **Acceptance:** Q7 "ORDER BY"; existing executor tests (`src/query/exec/tests.rs`) pass; PROFILE `held` reports the workspace peak.
- **Deps:** T15.

### T17. Spilling aggregation and distinct
- **Files:** `src/query/exec/ops.rs` (`Aggregate`, `Distinct`), `src/query/aggregate.rs` (state serialisation).
- **Requirement:** FR-LIM-008.
- **Approach:** Q3.
- **Acceptance:** Q7 "GROUP BY", "DISTINCT"; every `AggKind` state round-trips bit-exactly; existing aggregation tests pass.
- **Deps:** T15.

### T18. Write-operator and write-back buffers
- **Files:** `src/query/exec/write.rs`, `src/algo/mod.rs` (`write_node_values`, `write_rows`, `node_floats`).
- **Requirement:** FR-LIM-008, FR-ALG-003, new FR-LIM-007 (S1 of SC).
- **Approach:** Q4 rows 4, 5, 6, 11.
- **Acceptance:** Q7 "Write operators"; a `SET` over 8× the cap commits (with T11); an algorithm write mode over a graph whose `(id, value)` pairs exceed the cap commits; `written` is charged.
- **Deps:** T15, T11.

### T19. Transactional-import maps on `SpillMap`
- **Files:** `src/ops/bulk/import.rs`.
- **Requirement:** FR-IMP-002 (as changed in SC S1).
- **Approach:** Q4 row 12. Gap found here: SC T11 lists FR-IMP-002 but does not cover the id map, `skipped` and `unique` sets (`import.rs:201-209`).
- **Acceptance:** Q7 "Import"; an import whose id map exceeds the cap succeeds with T11.
- **Deps:** T15, T11.

### T20. Disk projection
- **Files:** `src/algo/projection.rs` (builder, `DiskProjection`, iterators, traits, sticky error; today's builder kept `#[cfg(test)]`), `src/storage/spill.rs` (`BlockArray<T>`, `CsrBuilder`), `src/algo/mod.rs` (`invoke`: build, sticky-error checks, `ids` stream for outputs), `src/algo/sched.rs` (sticky-error check per block).
- **Requirement:** FR-ALG-004 (changed, S1), FR-ALG-006.
- **Approach:** Q5 §5.1–5.3; Q6.
- **Acceptance:** Q7 "Projection", "Sticky error"; projection RAM independent of n and m (allocation counter at m and 4m, fixed n); entries compile against the new type (field accesses moved in T21).
- **Deps:** T15, T10 (cursors), T12 (ring for bulk cursors).

### T21. Algorithm entries over the disk projection
- **Files:** every entry module under `src/algo/` (`traversal.rs`, `paths.rs`, `centrality.rs`, `pagerank.rs`, `community.rs`, `clustering.rs`, `components.rs`, `similarity.rs`, `measures.rs`, `trees.rs`, `flow.rs`, `matching.rs`, `cycles.rs`, `structure.rs`, `kernels.rs`, `functions.rs`), `src/algo/sched.rs` (`map_spooled`), `src/algo/mod.rs` (`Run::emit` → `RowSpool`).
- **Requirement:** FR-ALG-001, FR-ALG-004, FR-ALG-005, FR-ALG-006.
- **Approach:** §5.3 accessors; §5.4 disk `Net`, `Simple`, sorted CSRs; the B\* and A\* rewrites of §5.6 (004, 011, 024, 027, 029, 035, 061–065, 078, 086, 090, 091, 112–115, 117, 120, 121, 163, 169, 171, 173, 176, 181, 203); outputs spooled.
- **Acceptance:** Q7 "Derived graphs", "Entries", "Rewrites"; all existing algorithm suites pass unchanged at `concurrency` 1 and 4.
- **Deps:** T20, T15.

### T22. Algorithm memory closure
- **Files:** `src/algo/*.rs` (every uncharged O(N)/O(E) allocation through `Mem`; reservation of petgraph-internal state before each petgraph call), `src/algo/mem.rs`, `src/algo/sched.rs` (per-worker reservation, worker reduction), `docs/evidence/` (measured `c_alg` per entry).
- **Requirement:** FR-LIM-003, FR-ALG-004 (changed).
- **Approach:** §5.5; class-C pre-check of the bounds in §5.6 before computing.
- **Acceptance:** for every entry, accountant reservation ≥ heap growth measured by the allocation counter during the run (tolerance recorded); Q7 "Class C"; worker reduction gives results equal to `concurrency` 4; `c_alg` per entry recorded in `docs/evidence/` and in `algorithm-entries.md` (S2).
- **Deps:** T21.

### T23. Query and algorithm RAM-bound test
- **Files:** the T14 harness (`src/suites/` or `tests/`), `docs/evidence/`.
- **Requirement:** FR-LIM-003, FR-LIM-008, FR-ALG-004; UQ4.
- **Approach:** Q7 "RAM bound".
- **Acceptance:** all workloads pass at 1× and 4× with tolerances and peak `/tmp/lpgram` space recorded in `docs/evidence/`.
- **Deps:** T14, T16, T17, T18, T19, T22.

### Dependency graph (new tasks)
```
T1 → T15
T15 → T16, T17
T15 + T11 → T18, T19
T15 + T10 + T12 → T20
T20 → T21 → T22
T14 + T16 + T17 + T18 + T19 + T22 → T23
(proposed) T15 → T11
```

---

## Spec changes to merge into S1 and S2

### Into S1 (functional specification)
- **New FR-LIM-008**: blocking query operators (sort, aggregation, distinct), the input and output buffers of data-modifying statements, transactional-import maps and algorithm result buffers SHALL spill to temporary storage in the database's `tmp/` folder when they reach their memory quota; a statement SHALL NOT fail for lack of memory while temporary storage has space and the operator's minimum workspace fits; results SHALL be identical, including row order and floating-point bits, whether or not an operator spills. Acceptance: forced-spill differential tests; ENOSPC fails with the storage-full GQLSTATUS.
- **FR-LIM-001 / FR-API-007**: a spillable operator that reaches the memory cap or the transaction memory limit spills instead of failing (pending the user's confirmation, §Open points).
- **FR-LIM-003**: query execution memory is bounded by per-operator quotas with disk fallback; acceptance adds "accounted memory does not grow with the number of rows a statement sorts, groups or writes".
- **FR-ALG-004** (replace): an algorithm run SHALL hold its projection on temporary storage, read with memory independent of the graph's size; per-node algorithm state SHALL be held in memory and charged to the cap; IF that state, or an entry's stated RAM bound (algorithm-entries.md, class C), would exceed the cap, THEN the statement SHALL fail under FR-LIM-001 before computing.
- **FR-STO-001**: replace "Algorithm runs … are bounded by the memory cap" by "algorithm runs are bounded by their per-node state and, for class-C entries, their stated bound (FR-ALG-004)".
- **FR-ALG-003**: write-back is not bounded by the memory cap (follows SC S1's FR-LIM-007 change).
- **FR-IMP-002** (SC S1 change): acceptance adds an import whose identifier map exceeds the cap.
- **FR-ALG-006**: note that the worker count may be lowered to fit per-worker state, without changing results.

### Into S2 (technical specification)
- **TS-08**: accountant users gain operator workspaces (Q_op = min(64 MiB, cap/16), minimum 128 KiB), spill primitives and projection build sorters; the SC-D13 table row "Query blocking operators, algorithm projection" is replaced by this study's rows.
- **TS-20 Execution "Memory"** (`query-engine.md:142`): blocking operators spill (Q2–Q4); sort key encoding; row codec; aggregation sorted mode; Distinct spill; write operator spools; spill quota test override.
- **TS-21**: the record value encoding is also the lossless row codec of spill files.
- **TS-25 Projection and Memory**: disk projection (block arrays, build by external sort, positioned reads, sticky error), derived graphs on disk, node state in RAM, worker reduction, `map_spooled`; new Rejected entries (buffer pool, shared cache, dual path, paged state, vertex-centric engines, mmap). The existing Rejected "Running algorithms on the stored trees directly" stays.
- **algorithm-entries.md**: a memory-class column (A/A\*/B/B\*/C) for all 97 entries, with `c_alg` (measured in T22) and the class-C bounds of §5.6.
- **TS-26**: transactional import maps on `SpillMap`.
- **TS-05**: spill file kinds `op-*`, `proj-*` in `tmp/` (SC-D12 naming).
- **TS-30**: forced-spill differential tests, projection equality tests, RAM-bound workloads for queries and algorithms.

---

## Open points for the user (no blocking decision)

1. **Transaction memory limit (51N73).** Decided here: spillable operators spill at the transaction limit too (UQ1 names only 51N72). Confirm, or keep 51N73 as a failure for spillable operators.
2. **19 class-C entries stay bounded by RAM** (§5.6), and the 68 B/B\* entries need their per-node state in RAM. Graphs whose node state exceeds the cap are not analysable by those entries. Lifting this needs other algorithms; none is designed here.
3. **Performance is unmeasured.** Every neighbour access becomes a positioned read plus a CRC check of a 4 KiB block; spilled operators encode every row. No timing was run (UQ4); a laboratory measurement on persistent storage is the follow-up.

## Unverified items
- DuckDB normalised-key sort details, PostgreSQL bounded top-N (`tuplesort_set_bound`) line, GraphChi PSW and X-Stream models, FlashGraph: trained knowledge, not relied on for a decision.
- Provisional constants: Q_op (64 MiB, cap/16), 128 KiB chunk, 4 096-byte blocks, 512-entry iterator buffer, run compaction above 8: from the cited references where one exists (PostgreSQL 4 MB/64 MB work memories, DuckDB divisor 16, SC-D2), otherwise to be fixed by measurement.
- `c_alg` per entry: not derived here; measured by T22.
- The bit-identity of entry 035 without predecessor lists is argued, not proven; T21's acceptance tests it.
