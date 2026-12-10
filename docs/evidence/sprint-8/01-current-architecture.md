# lpg: current persistence architecture against the disk-first goal (Sprint 8)

- Scope: read-only study of the crate at `/data/dev/xumiga/lpg`, branch `feature/8-persistence-first-architecture`, HEAD `4ca8972`, working tree clean.
- Method: code reading of `src/storage/**`, `src/tx/**`, `src/index/**`, `src/catalog/**`, the storage-touching parts of `src/query/**`, `src/algo/projection.rs`, `src/algo/mem.rs`, `src/api/database.rs`, `src/proc/builtin.rs`, `src/ops/bulk/*`, and the specs `docs/technical-spec/{storage,transactions-and-recovery,catalog-and-indexes,architecture}.md` and `docs/functional-spec/{non-functional,functional}-requirements.md`.
- No code was run. No timing was measured. The one memory measurement cited is an existing laboratory record (`docs/evidence/lab-sprint-1/report.md`). Sizes marked "derived" come from arithmetic on the code, not from a measurement.
- Severity scale (as the task defines it): **blocking** means RAM grows with data size, or the RAM is outside the memory cap and has no bound; **major** means RAM is capped but has no disk path, or there is a structural cost at 1–10 % cache; **minor** means everything else.

---

## (a) Component table

| Component | On disk | RAM only | RAM bounded? | Evidence |
|---|---|---|---|---|
| Data file, pages, B+trees (node, edge, adjacency, index, side, catalog, statistics, directory) | Yes: one paged file `data-<g>`, 8 KiB pages, CRC-32C per page | — | n/a | `src/storage/page.rs:24`; `docs/technical-spec/storage.md:34-72, 137-171` |
| Buffer pool (page cache) | — | Frames, page table | **Yes**, by the memory cap (frame table sized from the cap; page buffers charged) | `src/storage/pool.rs:184-227, 237-292`; lab: RSS growth / accounted bytes = 1.0022 / 1.0046 / 1.0342 at 100 / 10 / 1 % cache (`docs/evidence/lab-sprint-1/report.md:306`) |
| OS page cache | — | Kernel cache of `data-*` and WAL | Outside the cap (kernel-managed) | `storage.md:237, 257` |
| WAL (redo, full page images) | Yes: 16 MiB segments | Open-group images (≤ 2 groups) | Outside the cap; bounded by about 2× the pool (spec arithmetic) | `src/storage/wal.rs:89-99, 267-330`; `storage.md:243-246` |
| CONTROL, checkpoint | Yes | — | n/a | `storage.md:54-61`; `transactions-and-recovery.md` TS-11 |
| Free-page set | Persisted trunk chain | **The full list of free page numbers, loaded at open** | **No**: 8 B per free page, outside the cap | `src/storage/freelist.rs:35-36, 153-186, 240-249` |
| MVCC newest version | Yes: in the leaf, with `created_ts`/`deleted_ts` stamps | — | n/a | `storage.md:144-152`; `src/storage/btree/node.rs:470-474` |
| MVCC old versions | **No** | Version chains per `(tree,key)`, not durable | Charged to the cap; grow with update volume × oldest-snapshot age; no spill (forbidden by FR-LIM-005) | `src/tx/versions.rs:1-20, 68-119`; `functional-requirements.md:308` |
| Private write sets (uncommitted data) | No (NO-STEAL) | `BTreeMap` per transaction | Charged; one transaction ≤ cap | `src/tx/mod.rs:122, 737-755`; `functional-requirements.md:264` |
| Committed write-key sets (SSI) | No | `VecDeque` | Charged; freed only past the oldest serializable snapshot | `src/tx/conflict.rs:188-219` |
| Lock table, read sets | No | Yes | Charged | `src/tx/mod.rs:494-502`; `src/tx/conflict.rs:94-110` |
| GC work queues | No | `VecDeque<(ts, Tree, Box<[u8]>)>` per delete; seed-scan `Vec` after a crash | **No**: no reservation; grows with deletes while the horizon is held; the seed scan grows with every delete-stamped entry in the database | `src/tx/mvcc.rs:71-75`; `src/tx/commit.rs:557-570`; `src/tx/gc.rs:220-249` |
| Indexes (lookup, range, composite, point) | Yes: one stamped B+tree each | Per-commit derived writes (charged) | Yes | `src/index/mod.rs:12-26, 723`; `src/tx/commit.rs:370-383` |
| Index build | Side tree on disk; external sort to temp files | Sort buffers (charged) | Yes | `catalog-and-indexes.md` TS-18 steps 1-5; `src/index/build.rs:12, 70` |
| Catalog (objects, schema definitions) | Catalog tree | Full cache of the latest committed definitions | Schema-sized, not data-sized | `src/catalog/mod.rs:525-536, 649` |
| Tokens | Catalog tree | Full maps `ids`/`names`, loaded at open | Grows with distinct label, type and key names (schema), not with data | `src/catalog/mod.rs:428-429, 798` |
| Statistics | Statistics tree (saved at each checkpoint) | `BTreeMap<StatKey,u64>` | Keys per label, (label, type, direction) and index: schema-sized | `src/catalog/stats.rs:170-182, 264-272` |
| Query operators: scan, expand | — | Scan: chunks of 1 024 (`BATCH`). Expand: **the whole adjacency of one node** | Scan bounded. Expand grows with node degree and is uncharged | `src/query/exec/ops.rs:380-427, 515`; `src/storage/graph.rs:615-634`; `src/tx/mod.rs:617-660` |
| Query operators: Sort, Aggregate, Distinct, Write (eager) | — | All rows | Charged; no spill: over the cap the statement fails with 51N72 | `src/query/exec/ops.rs:766-990`; `src/query/exec/write.rs:391-420`; `src/query/exec/mod.rs:266-300` |
| Algorithm projection | — | CSR arrays | Charged; derived about 24 B/node + about 64 B/edge reserved; in RAM by requirement FR-ALG-004 | `src/algo/projection.rs:160-185, 286-461`; `src/algo/mem.rs:1-15` |
| Unlimited transactional scans (`scan_range`, `scan_prefix`, `index_scan`) | — | **The whole range, copied into a `Vec` before the callback** | **No**: uncharged; some callers scan whole trees | `src/tx/mod.rs:582-604, 617-660`; callers in §8 |
| Recovery replay | WAL | One group's frames | Outside the cap; ≤ the largest group | `src/storage/recovery.rs:233-262` |

---

## 1. On-disk format

**Files** (`storage.md:37-47`): `LOCK`, `CONTROL` (two 4 KiB slots, CRC-32C), one data file `data-<g>`, WAL segments `wal-<g>-<lsn>` of 16 MiB, and transient `wal-temp`, `CONTROL.tmp`, `BACKUP_END` and `sort-temp-*`. All files lie in one directory.

**Pages.** `PAGE_SIZE = 8192` (`src/storage/page.rs:24`). The header is 24 B (`page.rs:30`): a CRC-32C bound to the page number, the page LSN, the page type and the tree id (`storage.md:62, 268`). The checksum is verified on every read from disk (`pool.rs:27-29`, `pool.rs:385`). The data file grows in extents of 64 MiB or 1 % of the file (`datafile.rs:39`; `storage.md:92`). It never shrinks: no code path truncates it. Freed pages go to the free list only (`storage.md:73-92`).

**B+tree pages** (`src/storage/btree/node.rs:72-122`):
- The body starts at offset 50. Usable space is 8 142 B.
- Keys are at most 1 024 B (`MAX_KEY`). A value above 2 048 B (`MAX_INLINE`) is stored whole in an overflow chain of pages holding `OVERFLOW_CAP` = 8 192 − 36 B of data each.
- Leaves are compressed: a restart point every 16 entries (`RESTART_INTERVAL`); prefix compression for byte-string keys; varint field deltas for adjacency keys (`storage.md:153-157`).
- Each leaf entry has a `tag` varint: overflow bit, `created_ts` bit, `deleted_ts` bit (`node.rs:470-474`).
- Pages are B-link pages (Lehman–Yao): a high key and a right link (`storage.md:163-168`).
- Page 0 is the header (free-list head, `page_count`). Page 1 is the root of the tree directory, which maps tree id → root page (`storage.md:65-71`).

**Graph layout** (`src/storage/graph.rs:6-16`; `storage.md:139-143`). Each graph has three B+trees:
- **Node tree**: key = node id (8 B big-endian, `graph.rs:115-117`). Value = record (`src/types/record.rs:1-25`): label count, label tokens as varint deltas, then every property inline as header byte, key-token delta and payload. **Labels and properties are inline in one record.** There is no separate property store, label store or string store. A record above 2 048 B goes whole to an overflow chain.
- **Edge tree**: key = edge id. Value = src (8), dst (8), type (8), then a property record with no labels (`graph.rs:173-197`).
- **Adjacency tree**: key `(node 8, dir 1, type 8, neighbour 8, edge 8)` = 33 B (`ADJ_KEY_LEN`, `node.rs:88`; `graph.rs:125-148`). The value is empty. There are two immutable entries per edge (OUT and IN). **Finding a node's relationships** is one descent plus a sequential leaf scan of the prefix `(node[,dir[,type]])` (`graph.rs:152-161, 615-634`; `storage.md:171`).
- **Labels and types**: label tokens live in the node record. The edge type lives in the edge record and in the adjacency key. Token names live in the catalog tree, with an in-memory map (§6). **There is no label index unless the application creates a lookup index**: `SchemaKind::Lookup` is created only through the session API (`src/api/session.rs:877`), and no default is created (grep of `SchemaKind::Lookup`, §M7).

**What each B+tree is keyed by:**

| Tree | Key |
|---|---|
| directory | tree id (8 B BE) |
| node | node id |
| edge | edge id |
| adjacency | 33-B tuple above |
| lookup index | token + element |
| range or composite index | index id + value encodings + element |
| point index | index id + SRID + Hilbert key + element (`src/index/mod.rs:15-20`) |
| side tree | `(commit_ts, seq)` (`catalog-and-indexes.md` TS-18) |
| catalog | `(parent_id, name)`, reverse entries, token tables, schema definitions (TS-17) |
| statistics | `StatKey` (`src/catalog/stats.rs:26-32`) |

---

## 2. Buffer pool (`src/storage/pool.rs`)

- **Size.** The memory cap is a required argument of `create` and `open`, with no default (`src/api/database.rs:132-160`; FR-LIM-003). The pool may use the whole cap. The frame table has `cap / 8192` slots and is allocated at creation (`pool.rs:192-219, 267`). Page buffers are allocated only when the accountant grants them (`pool.rs:5-7`). A floor of 1 % of the cap is charged at creation and never released (`pool.rs:61-62, 195`).
- **Page table.** 128 shards, each a `RwLock<HashMap<u64,u32>>` with Fibonacci hashing (`pool.rs:53-92`).
- **Eviction.** A clock sweep with usage counts capped at 5 (PostgreSQL `BM_MAX_USAGE_COUNT`), as cited at `pool.rs:14-21, 57-59`. A hit increments usage (`pool.rs:344-354`). A load sets usage to 1 (`pool.rs:381`).
  - On the miss path the sweep takes the first unpinned frame with usage 0, clean or dirty with a durable page LSN.
  - A reservation for another user first sweeps clean frames only (`take_frame` `pool.rs:575-588`, `sweep` `:609-650`, `shrink_one` `:771-805`).
- **Dirty pages.** A frame is written only if its page LSN ≤ the durable LSN (WAL-before-data) (`pool.rs:22-26, 677-705`).
  - **The write happens synchronously in the thread that needs the frame** (`detach` → `flush`, `pool.rs:654-705`). There is no background writer.
  - Checkpoints write every dirty frame whose LSN is durable (`checkpoint_pass`, `pool.rs:518-570`).
- **Pinning.** A `PinnedPage` guard holds the pin (`pool.rs:168-173`). Pinned frames are never evicted. Dirty frames whose LSN is not yet durable cannot be written, so they cannot be evicted until their WAL group syncs (`pool.rs:22-26`).
- **Can every page be evicted?** Yes, unless it is pinned or dirty with a non-durable LSN. Inner and root pages get no special pinning. They stay resident only through usage counts (`storage.md:248`).
- **Cache miss.** `load` takes a frame, maps it under the shard's write latch, then calls `Datafile::read_page`, which is a positional `read_at` through the storage trait with checksum verification (`pool.rs:356-397`). Reads go through the OS cache: no `O_DIRECT`, no mmap (`storage.md:237`).
- **Working set larger than the pool.** The clock sweep keeps replacing frames. If every frame is pinned or dirty with a non-durable LSN, `fetch` fails with `MemoryLimit` (`pool.rs:323-327, 575-588`). There is no scan-resistant access strategy: a full scan's pages enter with usage 1, like any page.

---

## 3. WAL, checkpoint, recovery

- **What is logged.** Physical redo only: the full 8 KiB page image of every page a group changed, each page once per group, plus one commit frame (`transactions-and-recovery.md` TS-09, lines 3-6).
  - Frames are a fixed `FRAME_SIZE = 32 + 8192` B (`wal.rs:89-93`). The commit frame is padded to the same size (TS-09, "Frames").
  - Policy: NO-STEAL and redo-only, so no undo is logged and recovery has no undo pass (TS-09; TS-13, "No undo phase").
- **Group commit.** One writer thread per database writes each group, then calls `sync_data` (TS-09, "Writer"). The open group's images are copied under the commit latch into `OpenGroup.frames` (`wal.rs:267-330`), outside the cap.
- **When pages are flushed.**
  - By the clock sweep, when a frame is a victim and its LSN is durable (§2).
  - By checkpoints.
  - By recovery, which writes replayed images straight to the data file (`recovery.rs:14-18, 239-262`).
- **Checkpoint.** Fuzzy, with the redo point = durable LSN. It writes durable dirty frames, calls `sync_data`, writes `CONTROL`, then recycles segments (TS-11, lines 93-100).
  - Triggers: 15 min or 100 000 commits (`src/storage/engine.rs:160-162`), and also at clean close and at backup start. There is no WAL-size trigger (TS-11).
  - It first writes the statistics batch (TS-11, "Statistics first").
- **Torn pages.** No double-write buffer. Protection comes from the WAL full-page images plus the page checksum (TS-10).
- **Recovery.** Steps (TS-13):
  1. Replay valid groups from the redo point. Each group is buffered whole in `frames` before its images are written (`recovery.rs:233-262`).
  2. Discard the torn tail.
  3. Restore the counters.
  4. If the last close was not clean, run a GC seed scan of every tree (`gc.rs:220-249`).
  5. If the statistics are older than the recovered commits, run an exact statistics recount before open returns (`src/storage/graph.rs:775-835`; `src/index/mod.rs:1026-1040`).

  Steps 4 and 5 are full-database scans (§10).

---

## 4. MVCC

- **Newest committed version: on disk.** The node or edge record in its leaf carries `created_ts` as its `version_ts`, plus `deleted_ts` (`storage.md:144-152`). Adjacency, index and catalog entries are immutable and stamped. An update is a delete stamp plus a new entry (TS-14).
- **Older versions: RAM only, not durable** (`src/tx/versions.rs:1-20`). Structure: `HashMap<(tree, Box<[u8]>), VecDeque<Version>>` plus a FIFO `queue` (`versions.rs:68-75`). Each version is a whole before-image, overflow bytes included (`versions.rs:5-7, 38-47`). Recovery starts the store empty (`versions.rs:13-15`).
- **Snapshot read.**
  - `read_committed` does a page lookup. If the stamps are newer than the snapshot, it calls `versions.find`, which walks the chain newest to oldest (`src/tx/mod.rs:506-533`; `versions.rs:147-160`).
  - Scans do the same per entry (`tx/mod.rs:635-651`).
  - `find` allocates a `Box<[u8]>` per lookup to build the map key (`versions.rs:149`).
- **Spill.** None. TS-14 says "No escape from the cap … nothing is spilled to storage" (`transactions-and-recovery.md` TS-14). FR-LIM-005 makes this a requirement: the crate "SHALL NOT move old versions out of memory to storage" (`functional-requirements.md:308`).
- **RAM growth.** Old versions grow with the volume of updates committed since the oldest active snapshot. They are charged when the write enters the write set (`tx/mod.rs:752-753`). When the cap is reached, the statement that needs memory fails (FR-LIM-005).
  - Committed write-key sets grow with writes since the oldest serializable snapshot (`conflict.rs:188-219`; `gc.rs:86-90`).
  - Neither grows with database size.
- **Uncommitted versions.** Held in the private write set (`tx/mod.rs:122`). Under NO-STEAL they cannot reach disk before commit (TS-09).
- **GC** (`src/tx/gc.rs`). Runs after commits and every 30 s (`engine.rs:162`), on thread `lpg-gc`, **under the commit latch** (`gc.rs:82`). With horizon H, one pass:
  - frees versions (`versions.collect`);
  - frees write-key sets;
  - removes delete-stamped entries and dropped trees as one internal WAL batch (`gc.rs:67-210`).

  The queue of delete-stamped keys is in RAM with **no memory reservation** (`mvcc.rs:71-75`; `commit.rs:557-570`). After an unclean open, the seed scan collects every delete-stamped entry of every tree into a `Vec`, then into the queue (`gc.rs:220-249`).

---

## 5. Indexes (`src/index`)

- **On disk.** One stamped B+tree per index, with empty values (`index/mod.rs:12-20`). Constraint-owned range indexes are B+trees too (`index/mod.rs:44-51`).
- **Build.**
  - An external merge sort through the storage trait, with charged sort memory.
  - A bottom-up bulk build into pages owned by a logged build record.
  - Then a replay of the side tree (`catalog-and-indexes.md` TS-18 steps 3-5).
  - The side tree (`src/index/side.rs`) is an **on-disk, logged B+tree**, not RAM (TS-18, "Side tree"; `side.rs:36-75` per the spec).
  - No snapshot is held during the build, so old versions do not accumulate (TS-18, "Waits").
- **Update.** At commit, under the commit latch, `derive` (`index/mod.rs:723`) reads the latest committed record of every record the transaction wrote, and computes key diffs for every index on that graph. The derived writes join the commit batch (`commit.rs:370-383`).
  - The distinct-key statistic runs `live_with_prefix` prefix scans per changed prefix (`index/mod.rs:525-537, 621-645`).
  - All of these reads happen under the global commit latch.
- **Read.** `index_scan_chunk` reads at most `limit` committed entries (`index/mod.rs:1219-1272`). The executor calls it with `BATCH` = 1 024 (`ops.rs:394-422`).
  - Per chunk, it collects **every own write of the element tree**, not only those in the range, and re-reads each committed version (`index/mod.rs:1246-1270`).
  - `index_scan`, which has no limit, and `index_within` (point radius) materialise the full candidate set (`index/mod.rs:1200-1208, 1288-1328`).

---

## 6. Catalog and statistics

- **Catalog.** Persisted in the catalog B+tree. Loaded fully at open into `objects: BTreeMap<u64,Object>` and `schema: BTreeMap<u64,SchemaDef>` (`catalog/mod.rs:525-536, 649`). Updated on each catalog commit under the commit latch, so it is never stale. It is never evicted. Its size grows with the number of catalog objects, not with data.
- **Tokens.** Persisted. Fully loaded at open into two `HashMap`s (`catalog/mod.rs:428-429, 798`). Append-only, never evicted.
- **Statistics.** Persisted in the statistics tree at each checkpoint, with the last `commit_ts` they include (TS-17). Kept in RAM as `BTreeMap<StatKey,u64>`, plus a `saved` copy (`stats.rs:170-182`). Updated by the committer at apply. Keys are per label, per (label, edge type, direction) and per index: schema-sized.
  - **After a crash**, the open recounts every statistic. It scans every node tree, does a nested adjacency-prefix scan for every labelled node, then scans every ONLINE index (`graph.rs:775-835`; `index/mod.rs:1026-1040`). RAM stays schema-sized, but I/O and open time grow with the database size.
  - A label change on a node scans that node's whole adjacency prefix inside the commit latch (TS-17, "Label changes"; `graph.rs:693-760`).

---

## 7. Query engine and algorithms

- **Scans.**
  - Full node scans and index scans go chunk by chunk, `BATCH` = 1 024 (`src/query/exec/mod.rs:67`; `ops.rs:380-427`). Results stream to the caller one batch per `spawn_blocking` (TS-02).
  - **Expand** loads the full adjacency list of one node into `Vec<Adj>` (`ops.rs:515`; `graph.rs:615-634`). Underneath, `Transaction::scan_range` first copies every committed entry of the prefix into a `Vec` (`tx/mod.rs:630-651`). This is uncharged and grows with node degree.
- **Blocking operators.** Aggregate, Distinct, Sort and the eager Write buffer every row in RAM, charged through `Held::grow` (`ops.rs:766-990`; `write.rs:391-420`; `exec/mod.rs:266-300`). **There is no spill to disk.** Over the cap the statement fails with 51N72. An external sorter exists (`src/storage/sort.rs`), but only index builds and bulk loads use it (`index/build.rs:70`; `ops/bulk/fast.rs:59`; `csv.rs:277`; `graphml.rs:402`).
- **Algorithm projection** (`src/algo/projection.rs`). Reads the snapshot in chunks of 4 096 (`projection.rs:89, 215-238`) into CSR arrays, with every array charged through `Mem` (`mem.rs:1-15, 47-80`).
  - Final arrays (`Projection<u32>`, `projection.rs:160-185, 476-510`):
    - per node: `ids` 8 B + `fwd.row` 8 B + `rev.row` 8 B = **24 B/node**, plus 8 B per numeric node property and 8 B per label if requested;
    - per edge: `fwd.col` 4 + `rev.col` 4 + `edge_ids` 8 + `rev_slot` 8 = **24 B/edge**, plus 8 B per edge property and 8 B with types.
  - During the build: `fwd_col`/`rev_col` as `usize` (16) + `edge_ids` 8 + `rev_edge` 8 + `by_id` 16 + `rev_slot` 8 + the narrowed copies 8. `Held::grow` only grows during a run (`exec/mod.rs:283-300`), so the reservation is about **64 B/edge + 24 B/node** (derived, not measured).
  - Requirement FR-ALG-004 mandates the in-memory projection: over the cap the statement fails (`functional-requirements.md:232`).

---

## 8. Other components that load data proportional to database size

1. **Free-page set, loaded whole at open.** `FreeList::load` walks every trunk and pushes every free page number into a `VecDeque<u64>` (`freelist.rs:153-186, 240-249`). This memory is outside the cap (`freelist.rs:35-36`; `storage.md:245`).
   - The file never shrinks, so the free list keeps every page freed by deletes, dropped trees and GC.
   - Example (derived): 1 TiB of freed pages = 134 M pages → about 1 GiB of RAM.
2. **`Transaction::scan_range` / `scan_prefix` with no limit.** Both call `scan_chunk(…, usize::MAX, …)` (`tx/mod.rs:582-604`). That function copies every visible entry, key and value, into `committed: Vec` before calling `f` (`tx/mod.rs:630-651`). This memory is uncharged, and returning `false` from `f` does not stop the copy. Callers:
   - `Database::check_integrity` data counts: **the whole node tree and the whole edge tree of every graph, values included** (`src/api/database.rs:631-645`). Grows with database size.
   - `point.nodesWithinDistance` / `point.edgesWithinDistance` without a point index: the `Vec<(id, record bytes)>` of **every element of the tree** (`src/proc/builtin.rs:494-512`, called at `:458-465`). Grows with graph size.
   - `delete_node`: a `BTreeSet` of all the node's edges (`graph.rs:456-462`). Grows with degree.
   - `expand`: grows with degree (§7).
   - `index_within` (point index) through `index_scan`: grows with the result candidates (`index/mod.rs:1308`).
3. **GC seed scan after an unclean open** (`gc.rs:220-249`). Grows with the number of delete-stamped entries in the database. It is uncharged and runs on a background thread while the database serves.
4. **GC queues during normal running** (`commit.rs:557-570`). One `(u64, Tree, Box<[u8]>)` per deleted key, with no reservation. They are kept until the horizon passes. Each pass `retain`s over the whole queue under the commit latch (`gc.rs:94-117`).
5. **Recovery group buffer** (`recovery.rs:239-262`). Bounded by the largest group written by the previous run, not by data size. Listed for completeness.
6. **Transactional import** (`src/ops/bulk/import.rs:201-209, 251-259`). The id map `HashMap<(String,String),u64>` and the write set are charged; they bound the import to the cap (TS-26 "Memory", `operations.md:135`). The fast initial load uses external sort and is not bounded this way.

Not proportional to data: the catalog, tokens, statistics, lock table, `Readers` registry (`freelist.rs:377+`, bounded by peak concurrency) and the WAL segment map.

---

## 9. Caches present and their invalidation

| Cache | Replacement | Invalidation | Evidence |
|---|---|---|---|
| Buffer pool | Clock sweep with usage counts 0..5 | None needed: the single copy of each page. Dirty pages are written back (eviction or checkpoint) after their WAL is durable. A batch undo restores page copies (`undo_restore`/`undo_keep`). | `pool.rs:14-26, 913-970` |
| OS page cache | Kernel | Kernel | `storage.md:237, 257` |
| Catalog cache (objects, schema) | None (all resident) | Write-through on each committing catalog change, under the commit latch | `catalog/mod.rs:525-536` |
| Token map | None (all resident) | Append-only, at token creation | `catalog/mod.rs:428-429`; TS-17 "Tokens" |
| Statistics | None (all resident) | Updated on commit apply; persisted at checkpoint; recounted after a crash | `stats.rs:170-224` |
| Old-version store | Not a cache (only copy) | Freed by GC horizon (FIFO by replace timestamp) | `versions.rs:162-185` |
| Per-commit `committed_labels` | `HashMap`, one commit's lifetime | Dropped after the commit | `graph.rs:643-662` |
| Plan cache | **None** (grep for "plan cache", LRU and TTL: no hits) | — | — |

No TTL-based cache exists. LRU is rejected in the spec in favour of a clock sweep (`storage.md:262`).

---

## 10. Read and write cost characteristics (from code; no timing run)

- **Point lookup (node or edge by id).** `use_tree` reads the directory once per tree per transaction (`tx/mod.rs:355-395`). Then one root-to-leaf descent, h page fetches, each a hash lookup, pin and shared latch (`btree/mod.rs:542-579`). Inside the leaf: a search over restart points plus a decode of up to 16 entries. Overflow records read their whole chain (`btree/mod.rs:598-638`). M-LAYOUT measured height 4 at 10 M nodes and 100 M edges (`storage.md:178`; not re-measured here).
- **One-hop expansion.** One descent plus a sequential leaf scan of the prefix (`storage.md:171`). M-LAYOUT measured 0.8–1.2 misses per uniform 1-hop at 10 % cache (`storage.md:248`; not re-measured).
- **Label scan without a lookup index.** A full node-tree scan that reads every record **including all inline properties** (`ops.rs:382-392`; planner falls back to `AllNodesScan`, `query/plan/mod.rs:434`).
- **Property update.**
  - The whole record is re-encoded and rewritten in its leaf.
  - The whole before-image is copied into RAM (`versions.rs:98-119`).
  - A record above 2 048 B writes a new overflow chain and frees the old one, which also changes a free-list trunk (`btree/write.rs:822-850, 927`).
- **WAL volume per commit** (derived from constants):
  - each page changed in a group costs 8 224 B (`wal.rs:89-93`);
  - the commit frame is padded to 8 224 B (TS-09);
  - a single-edge-insert commit alone in its group changes ≥ 3 leaves (edge tree, adjacency OUT, adjacency IN), so ≥ 4 frames ≈ 32.9 KB, plus index pages;
  - every dirty page is written once more to `data` at eviction or checkpoint.

  The spec records this cost and marks the volume unverified (TS-09, "Known cost").
- **Write serialisation.** Every commit applies under one global commit latch (`commit.rs:359`). Under that latch the committer:
  - validates serializable read sets;
  - runs index derivation, which reads committed records;
  - runs `stats_delta`, which reads committed labels and, on a label change, the node's whole adjacency;
  - applies the batch.

  GC passes do point reads under the same latch (`gc.rs:82, 177-185`). At 1–10 % cache these reads can miss, and each miss blocks every writer.
- **Long store scans** (recount, seed scan, integrity check) hold one page-reuse registration for the whole scan (`btree/mod.rs:748`). Pages freed meanwhile are not reusable until it ends (TS-05 "Reuse"), so the file can grow during such scans.

---

## (c) Ranked gaps against "disk-first, RAM only as a cache"

### Blocking (RAM grows with data size, or uncapped)

1. **B1 — Unlimited transactional scans copy whole ranges into uncharged RAM.** `Transaction::scan_chunk` with `limit = usize::MAX` buffers every visible key and value before calling the callback (`src/tx/mod.rs:599-604, 630-651`).
   - Callers that grow with data size: `check_integrity` data counts over every node and edge tree (`src/api/database.rs:631-645`); `point.*WithinDistance` without an index (`src/proc/builtin.rs:494-512`).
   - Callers that grow with degree: the `Expand` operator (`ops.rs:515` → `graph.rs:615-634`); `delete_node` (`graph.rs:456-462`).
   - Not charged to the cap, so FR-LIM-003 is not enforced on these paths.
2. **B2 — The in-memory free-page set** is loaded in full at open, 8 B per free page, outside the cap, and the file never shrinks (`freelist.rs:35-36, 153-186, 240-249`; `storage.md:245`). It grows with the number of free pages, which can approach the size of the data file after large deletes or drops.
3. **B3 — GC queues are uncharged and unbounded.** One `Box<[u8]>` key per deleted entry until the horizon passes (`commit.rs:557-570`; `mvcc.rs:71-75`). After an unclean open, the seed scan collects every delete-stamped entry in the database (`gc.rs:220-249`). Each pass `retain`s over the whole queue under the commit latch (`gc.rs:94-117`).

### Major (capped, but no disk path; or a structural cost at 1–10 % cache)

4. **M1 — MVCC old versions are RAM-only and not durable** (`versions.rs:1-20`). They grow with update volume × the age of the oldest snapshot; at the cap, statements fail. **This conflicts directly with the sprint goal "MVCC versions persisted on disk"**, and FR-LIM-005 currently *forbids* moving them to storage (`functional-requirements.md:308`). A specification change is needed (open question Q1).
5. **M2 — No spill for query blocking operators** (Sort, Aggregate, Distinct, eager Write) (`ops.rs:766-990`; `write.rs:391-420`). Large `ORDER BY`, `GROUP BY`, `DISTINCT` or bulk `SET` fail with 51N72 instead of using disk. The external sorter exists but is not wired to the executor (`src/storage/sort.rs`; users listed in §7).
6. **M3 — NO-STEAL bounds one transaction to the cap.** The write set (`tx/mod.rs:122, 755`), and the changed pages, which cannot be evicted until their group is durable (`pool.rs:22-26`). FR-STO-001 states this bound (`functional-requirements.md:264`). Bulk updates and transactional imports larger than RAM are impossible.
7. **M4 — Committed write-key sets (SSI) are RAM-only**, freed only past the oldest serializable snapshot (`conflict.rs:188-219`).
8. **M5 — The algorithm projection is in RAM**: about 24 B/node + 64 B/edge reserved (derived, §7). Mandated by FR-ALG-004 (`functional-requirements.md:232`). Graphs whose projection exceeds the cap cannot be analysed.
9. **M6 — Disk reads under the global commit latch**: index derivation (`index/mod.rs:723`, called at `commit.rs:370`), `stats_delta` including the full adjacency scan of a node whose labels change (`graph.rs:693-760`), and GC point reads (`gc.rs:82, 177-185`). At 1–10 % cache each miss stalls every writer. Update latency and throughput degrade with data size.
10. **M7 — No default label or edge-type lookup index.** A label-filtered match without a user-created lookup index scans the whole node tree, reading every record with its inline properties (`ops.rs:382-392`; `query/plan/mod.rs:434`; `SchemaKind::Lookup` is created only through `src/api/session.rs:877`).
11. **M8 — Crash-open work grows with database size.** An exact statistics recount, with a nested adjacency scan per labelled node, runs **before open returns** (`graph.rs:775-835`; `index/mod.rs:1026-1040`), plus the full-tree GC seed scan (`gc.rs:220-249`). Open time after a crash therefore grows with data size.
12. **M9 — Physical full-page WAL.** ≥ 8 224 B per page per group plus a padded commit frame; ≈ 32.9 KB for a lone single-edge commit (derived, §10). Each page is written again at checkpoint or eviction. The spec records physiological logging as the fallback (TS-09 "Rejected").

### Minor

13. **m1** — Synchronous dirty-page writes on the reader's miss path; no background writer (`pool.rs:654-705`).
14. **m2** — No scan-resistant buffer strategy: full scans enter pages with usage 1 like point reads (`pool.rs:381`). PostgreSQL uses ring buffers for bulk reads (`src/backend/storage/buffer/README`, from trained knowledge, not re-verified here: UNVERIFIED citation).
15. **m3** — OS page cache double-caches the pool, outside the cap (`storage.md:257`). WAL group images are outside the cap, up to about 2× the pool (`storage.md:243-246`). The lab measured RSS at 2.1× the accountant in one workload, 33.7 MB of it WAL buffers (`docs/evidence/lab-sprint-1/report.md:678`).
16. **m4** — Any property change rewrites the whole record and copies the whole before-image. Records above 2 048 B rewrite their full overflow chain (`btree/write.rs:822-850, 927`).
17. **m5** — `index_scan_chunk` gathers every own write of the element tree on every chunk (`index/mod.rs:1246-1270`): O(own writes) per chunk.
18. **m6** — `Versions::undo` does a linear search of the whole queue (`versions.rs:135-141`). `Versions::find` allocates a key per lookup (`versions.rs:149`).
19. **m7** — Long store scans block page reuse for their duration, so the file can grow (`btree/mod.rs:748`; TS-05 "Reuse").
20. **m8** — Recovery buffers a whole group outside any cap (`recovery.rs:239-262`). Bounded by the previous run's largest group.

### Already aligned with the goal (no gap)

- All graph data, indexes, the catalog and statistics are persisted in checksummed B+trees.
- The buffer pool is bounded by the cap, evicts with a clock sweep and reads misses from disk. The lab measured RSS growth / accounted bytes ≈ 1.00–1.03 at 1–100 % cache (`docs/evidence/lab-sprint-1/report.md:306`).
- Query scans and the projection read in chunks.
- Index builds use external sort and an on-disk side tree.
- The catalog, tokens and statistics are schema-sized.

---

## (d) Open questions (not settled by this study)

1. **Q1 (specification conflict).** The sprint goal says MVCC versions must be on disk. FR-LIM-005 says the crate SHALL NOT move old versions to storage (`functional-requirements.md:308`), and TS-14 rejects spilling. The user must decide whether FR-LIM-005 changes. The same applies to FR-STO-001's bound on one transaction's writes (`:264`) and FR-ALG-004's in-memory projection (`:232`): does the sprint goal override them, or keep them?
2. **Q2.** Is NO-STEAL (redo-only WAL) still acceptable if large transactions must exceed RAM? STEAL requires undo logging (TS-09 "Rejected": ARIES/InnoDB).
3. **Q3.** RSS against database size at open and in steady state was **not measured** in this study. Code reading predicts:
   - clean-open RSS ≈ pool frame table (grows with the cap) + free-page set (grows with free pages) + catalog;
   - independent of live data size otherwise.

   This needs confirmation by a measurement on persistent storage at two database sizes. The only existing measurement covers the pool alone (`lab-sprint-1/report.md:306`).
4. **Q4.** The real peak memory against the cap (TS-08 states 3× cap as arithmetic) is still unverified (`storage.md:246`).
5. **Q5.** The WAL volume per commit and the write amplification on real workloads are unmeasured (TS-09 "Known cost"). The 32.9 KB figure above is arithmetic.
6. **Q6.** The projection reservation of about 64 B/edge is derived from code. The Sprint 5 lab recorded accountant peaks (`docs/evidence/lab-sprint-5/report.md:127-134`) but not a per-edge figure.
7. **Q7.** Whether a crash-open recount of statistics before `open` returns is acceptable at TB scale, or must become incremental or asynchronous, is a product decision.
8. **Q8.** No evaluation was made of other replacement policies (2Q, ARC, CLOCK-Pro, ring buffers) or of TTL. The spec rejects LRU only for bookkeeping cost (`storage.md:262`). Choosing a policy needs the reference-study procedure of `CLAUDE.md`.
