---
title: Storage
status: draft
last-reviewed: 2026-12-10
related:
  - architecture.md
  - transactions-and-recovery.md
  - catalog-and-indexes.md
  - interfaces.md
---

# Storage

Graphs far larger than memory are a primary target. Efficiency is judged with the cache holding 1 % to 10 % of the data, on the reference hardware ([NFR-PERF-005](../functional-spec/non-functional-requirements.md#performance), [NFR-PERF-006](../functional-spec/non-functional-requirements.md#performance)). Every decision below is checked against that case.

## TS-04 Own storage engine

- **Decision**: lpg implements its own page file, buffer pool, B+tree, WAL, checkpoint and recovery, on `std`, with `rustix` for the file-system calls that `std` lacks ([TS-03](interfaces.md#ts-03-storage-abstraction)).
- **Satisfies**: FR-STO-001, FR-STO-002, FR-STO-003, FR-TX-002, FR-REC-002, FR-REC-005, FR-REC-007, FR-REC-008, FR-LIM-003, FR-OPS-001, NFR-SAFE-001, NFR-PERF-003.
- **Evidence**: assessment of each embedded store as a dependency ([P-STO](../evidence/research/research-01-storage.md) §Q1, with file and line references):

  | Crate | Verdict | Blocking reason |
  |---|---|---|
  | redb 4.3.0 | study only | One writer at a time. Checksums are verified only by repair and `check_integrity`, not on reads (FR-REC-005). After ENOSPC every read fails (FR-REC-007). No log, no backup API. |
  | fjall 3.1.10 | study only | No pluggable filesystem (FR-STO-002, NFR-VER-004). |
  | sled 0.34.7 | study only | No filesystem trait; last stable release 2021. |
  | heed 0.22.1 (LMDB) | study only | `EnvOpenOptions::open` is an `unsafe fn` (NFR-SAFE-001); one writer; no memory cap. |
  | rocksdb 0.25.0 | study only | The C API exposes only the default and in-memory `Env`, so ABS-003 is impossible; C++ build. |
  | surrealkv 0.21.4 | study only | Opens files with `std::fs` directly. |
  | turso_core 0.8.1 | study only | A SQL engine, not a storage library. |

- **Rejected**: every crate above, for the reason given.

## TS-05 Files and pages

- **Decision**:
  - **Files.** A database location holds:
    - `LOCK`, the lock target ([TS-27](#ts-27-single-process-lock));
    - `CONTROL`;
    - `data-<g>`, one paged file whose page 0 is the header page (below);
    - `wal-<g>-<lsn>`, the WAL segments ([TS-09](transactions-and-recovery.md#ts-09-wal-and-group-commit));
    - `wal-temp`, present only while a segment is being created ([TS-09](transactions-and-recovery.md#ts-09-wal-and-group-commit));
    - `CONTROL.tmp`, present only while create or restore writes `CONTROL` (below);
    - `BACKUP_END`, present after a restore until an open has recovered past the backup's end ([TS-26](operations.md#ts-26-backup-restore-import-and-export));
    - `tmp/`, the folder of spill files (Spill files, below).

    `<g>` is the file-set generation, starting at 1. Only migration changes it ([TS-28](operations.md#ts-28-format-versioning-and-migration)).

    **Leftovers.** Only names the crate creates are ever removed; `LOCK` and files the crate does not create never are (`is_leftover`, `src/storage/engine.rs:133-138`).
    - **At open**, after `CONTROL` is read: `data-<h>` and every `wal-<h>-<lsn>` with `<h>` ≠ `<g>`, `wal-temp` and `CONTROL.tmp`. If open removed any of them, it then calls `sync_dir` once (`src/storage/engine.rs:571-593`). Open then calls `create_dir(tmp)` and removes every file in `tmp/` (one `list`), with no `sync_dir`.
    - **At create**, before its first `sync_dir` (below): every `data-<h>` and `wal-<h>-<lsn>` of any generation, `wal-temp`, `CONTROL.tmp` and `BACKUP_END` (`src/storage/engine.rs:433-446`). A location without `CONTROL` holds no database, so these files belong to none. An interrupted restore can leave the WAL segments of another database; without their removal, the new database would replay them from redo point 0. Create then calls `create_dir(tmp)` and removes every file in `tmp/`, so that no stale file collides with a spill file name.

    Every database file lies directly in the location (user decision 2026-10-02). The one subdirectory is `tmp/`, which holds only spill files (user decision 2026-12-10, sprint 8 DECISION comment 89; FR-LIM-008). One `sync_dir` of the location makes the names of `CONTROL`, data and WAL files durable. `tmp/` is never synced: nothing in it must survive a crash.
  - **Spill files** (`storage::spill`; design D12 and Q4, Q5 of [M-S8D](../evidence/sprint-8/03-storage-core-design.md), [M-S8Q](../evidence/sprint-8/04-query-algo-design.md)). Private, non-durable files in `tmp/`, written through the storage trait ([TS-03](interfaces.md#ts-03-storage-abstraction)). Users: write-set runs ([TS-14](transactions-and-recovery.md#ts-14-mvcc)), the external sorter of index builds and fast loads ([TS-18](catalog-and-indexes.md#ts-18-indexes-and-constraints), [TS-26](operations.md#ts-26-backup-restore-import-and-export)), query operators and transactional-import maps ([TS-20](query-engine.md#ts-20-binder-planner-and-execution), [TS-26](operations.md#ts-26-backup-restore-import-and-export)), and algorithm projections ([TS-25](algorithms.md#ts-25-graph-algorithms)).
    - **Names.** `<kind>-<n>`, where `<n>` comes from one per-open `AtomicU64`: `ws` (a write-set run), `sort` (a sorter run of an index build or a fast load), `op` (a file of a statement's operator: sorter run, row spool or map), `proj-<n>-<array>` (an array of an algorithm projection or derived graph). Each is created with `create` (create-new), so a name collision is an error, never an overwrite.
    - **Lifetime.** A file is removed when its owner drops it, on abort, and on any error; a failed write (ENOSPC included) removes it at once (`SpillWriter::flush`, `src/storage/spill.rs`). Open and create clear `tmp/` (Leftovers, above).
    - **`SpillFile`.** Append-only, written through a buffer of whole blocks reserved from the accountant ([TS-08](#ts-08-buffer-pool-and-memory-cap)): 64 KiB for a run; the sorter's share of its sort buffer for a sorter run. Blocks of 4 096 bytes framed `[len u32][CRC-32C u32][payload]`, 4 088 payload bytes in every block but the last, so a payload position maps to its block by a division (rmp #74 DECISION). Read by positioned reads of whole blocks, with one block buffer per open cursor; the sorter reads several blocks at once into its run buffer. A block whose length or CRC-32C fails fails the statement that reads the file with an `InvalidData` I/O error (GQLSTATUS 50N00); the database stays usable, because no shared state is affected.
    - **Run** (`RunWriter`, `RunReader`). Sorted records with strictly increasing keys, each in the sorter's record format: a key length (u16), a value length (u32), the key and the value, little-endian; then one 8-byte offset per record; then a footer: record count, offset-array position, first and last key (each after its u16 length), the footer length (u32) and its CRC-32C. The writer keeps the offsets in a second spill file and copies them after the records at the end, so its memory does not grow with the record count. Point lookup by binary search over the offset array; range cursor from a lower bound.
    - **`RowSpool`.** An append-only FIFO of rows: rows stay in memory up to its workspace ([TS-20](query-engine.md#ts-20-binder-planner-and-execution) Memory), then it writes them, and every later row, to a `SpillFile`; it returns them in append order with one block buffer.
    - **`SpillMap`.** An ordered byte map with "newest wins": an in-memory `BTreeMap` up to its workspace, then frozen as a run; a point lookup reads the map, then the runs from newest to oldest. More than 8 runs are compacted into one.
    - **`BlockArray<T>`.** Fixed 4 096-byte blocks: 4 088 payload bytes (511 `u64` or `f64`, or 1 022 `u32`), a CRC-32C (u32) and 4 zero bytes. Element `i` is in block `i / per_block`. Read by positioned reads with a private block buffer per reader, not through the buffer pool.
    - **Accounting.** A user decides to spill from its memory reservations; the accountant enforces the cap. Disk bytes are not part of the cap; the counter `store.spill_bytes` ([TS-24](interfaces.md#ts-24-procedures-functions-metrics-and-events)) adds each spill file's length when the file is removed, as PostgreSQL adds a temporary file's size to `temp_bytes` when it deletes the file (R-PG @ `71e406c` `src/backend/storage/file/fd.c:1515-1521`, `src/backend/utils/activity/pgstat_database.c:229`). ENOSPC on a spill write fails the statement with the storage-full error, an `Io` error of kind `StorageFull` (GQLSTATUS 50N00, [interfaces.md](interfaces.md#gqlstatus-codes); FR-REC-007), and removes the file. There is no disk quota.
  - **`CONTROL`** has two 4 KiB slots. Once `CONTROL` exists, they are written alternately in place with `write_at` and then `sync_data`. Each slot holds:
    - a sequence number, magic, format version, page size, database UUID and active generation `<g>`;
    - a clean-shutdown flag ([TS-11](transactions-and-recovery.md#ts-11-checkpoint)) and the checkpoint redo point;
    - the counters: highest commit timestamp, next element identifier, next catalog object identifier, next token identifier;
    - a CRC-32C.

    The valid slot with the higher sequence number is authoritative. Page 0 of `data-<g>` must hold the same format version; a mismatch is corruption. If `data-<g>` is absent while `CONTROL` exists, the open fails as corruption (FR-REC-003); open never recreates it.
    - **One invalid slot** at open is treated as a torn `CONTROL` write: the database opens from the valid slot, the next `CONTROL` write (always to the non-authoritative slot) rewrites the invalid one, and the event is counted in a metric ([TS-24](interfaces.md#ts-24-procedures-functions-metrics-and-events)). This is the exception to FR-REC-003 set by the user decision of 2026-10-02. If both slots are invalid, the open fails (FR-REC-003).
  - **Pages.** 8 KiB, fixed at creation. Page header: CRC-32C bound to the page number ([TS-12](#ts-12-checksums-corruption-and-integrity-check)), page LSN, page type, tree identifier. The page number itself is not stored. Leaf and inner pages are slotted. A leaf entry's tag and stamps follow [TS-06](#ts-06-graph-layout) Stamp encoding.
  - **Overflow.** A value longer than 2 048 bytes, a quarter of the page, is stored whole in a chain of overflow pages. Its entry keeps the value length and the first overflow page number.
  - **Key size.** A key is at most 1 024 bytes; a write with a longer key fails. A leaf therefore always holds its high key ([TS-06](#ts-06-graph-layout)) and at least two entries of the largest size, so every split succeeds.
    - **Stamped trees.** A base key is at most 1 016 bytes (1 024 − 8), so that a version entry's key, the base key plus 8 bytes, fits ([TS-06](#ts-06-graph-layout) Version entries); a longer base key fails with `InvalidArgument`. The B+tree checks it on every stamped write of a batch, a write with a commit timestamp, before any page changes (`check_key_size`, `src/storage/btree/mod.rs`); index keys are checked against it where they are derived, also for bulk builds and fast loads, whose writes are unstamped (`check_index_key`, `src/index/mod.rs`). Catalog names are bounded so that their escaped key fits: at most 1 005 bytes, each 0x00 byte counted twice (`MAX_NAME`, `src/catalog/mod.rs`); token names, in unstamped entries, stay at 1 014 bytes. The base keys of each stamped tree are prefix-free: fixed-width keys in node, edge and adjacency trees; self-delimiting value encodings followed by the 8-byte element in index trees ([TS-21](values-and-types.md#ts-21-values-and-types)); escaped names in catalog name keys ([TS-17](catalog-and-indexes.md#ts-17-catalog-and-statistics) Catalog tree). Design D1 ([M-S8D](../evidence/sprint-8/03-storage-core-design.md)).
  - **Header page and tree directory.**
    - Page 0 holds the magic, the format version, the head and tail trunk pages of the free list, the free page count (listed pages not yet taken, trunk pages excluded), the next tree identifier and `page_count` (`Header`, `src/storage/datafile.rs`).
    - `page_count` is the high-water mark of `data-<g>`: pages below it are in use, in the free list, or owned by a build record (Build pages, below); pages at or above it are reserved but unused. Without it, the reserved but unused pages could not be told from used pages after a reopen.
    - Page 1 is the root of the **tree directory**, a B+tree that maps each tree identifier to its root page. The directory is tree 0. Other tree identifiers are `u64`, start at 1, are monotonic and are never reused.
    - **Directory entry** (`decode_directory_entry`, `dropped_directory_entry`, `src/storage/btree/mod.rs:111-135`). Key: the tree identifier, 8 bytes big-endian. Value: the root page, 8 bytes little-endian; once a commit has dropped the tree, followed by that commit's timestamp, 8 bytes little-endian. The 16-byte value is the drop marker: the dropping commit writes it, and garbage collection frees the tree's pages in steps and removes the entry ([TS-14](transactions-and-recovery.md#ts-14-mvcc) Garbage collection). While the tree is being freed, the marker is followed by the walk cursor: the high key of the last fully freed subtree (design D6, [M-S8D](../evidence/sprint-8/03-storage-core-design.md)).
    - **Build record** (`build_key`, `encode_ranges`, `src/storage/btree/bulk.rs:117-143`). Key: the tree identifier, 8 bytes big-endian, then the byte 1. Value: the ranges of pages a bulk build owns, each its first page and its length, 8 bytes little-endian each (Build pages, below).
    - A root page keeps its number for the life of its tree: a root split moves the root's entries into new child pages and leaves the root in place. The directory's tree entries therefore change only when a tree is created, dropped, freed by garbage collection, or installed as a new tree by a bottom-up build ([TS-26](operations.md#ts-26-backup-restore-import-and-export)). An index build installs its tree into the index tree's existing root page ([TS-18](catalog-and-indexes.md#ts-18-indexes-and-constraints) step 4). Build records change with each run, install and release.
    - Pages 0 and 1 change like any other page: under the commit latch, logged in the WAL ([TS-09](transactions-and-recovery.md#ts-09-wal-and-group-commit)). Each change is therefore atomic with its commit.
  - **Free space** (design D5, [M-S8D](../evidence/sprint-8/03-storage-core-design.md)).
    - Free pages are kept only in the persisted free list, a FIFO chain of trunk pages (`src/storage/freelist.rs`). No set of free pages is held in memory: the free list's memory is its fields of page 0, the head and tail trunks and the free page count (`Cursors`).
    - **Trunk.** `next` (8 bytes), `entries` (4), `taken` (4), `max_batch` (8), then page numbers, 8 bytes each: 1 018 per trunk.
    - **Free** (in write batch `b`): append the page to the tail trunk and set its `max_batch` to `b`. When the tail trunk is full, or the list is empty, a page from the reserve becomes the new tail trunk: a freed page never becomes a trunk, because a reader may still hold it.
    - **Allocate**: take the next entry of the head trunk if its `max_batch` is at most the reuse fence (Reuse, below); otherwise take a page from the reserve. A head trunk whose entries are all taken is itself reused.
    - **Reuse.** A page freed by write batch `b` enters the persisted list in that batch. It may be reused only when no tree reader can still hold its number ([TS-06](#ts-06-graph-layout)):
      - every write batch has a number, one above the batch before it, whether it succeeds or is undone. Write batches are a commit's apply step ([TS-16](transactions-and-recovery.md#ts-16-commit-protocol) step 6) and the internal batches of [TS-09](transactions-and-recovery.md#ts-09-wal-and-group-commit) (Members);
      - each tree read operation registers, when it starts, the number of the last batch whose apply has finished, and withdraws it when it ends (`Readers`, `src/storage/freelist.rs:434-663`; Registry, below). every tree scan reads through one leaf scan (`LeafScan`, `src/storage/btree/scan.rs`), which withdraws its registration and registers again every 64 leaves, descending again from its position, so a long scan, a transaction cursor's included, does not hold the fence for its whole length ([TS-14](transactions-and-recovery.md#ts-14-mvcc) Cursors);
      - the reuse fence is the minimum registered value; a trunk's pages become reusable when its `max_batch` is at most the fence. The gate is per trunk, so at most one trunk (1 018 pages, about 8 MiB) waits longer than a per-page rule would make it.

      The rule counts batches, not commit timestamps: an undone batch gives its `commit_ts` back but must advance the reuse fence ([TS-16](transactions-and-recovery.md#ts-16-commit-protocol) step 6 undo, item 3); internal batches draw no `commit_ts`; and the index builder ([TS-18](catalog-and-indexes.md#ts-18-indexes-and-constraints) step 3) and the page checks of the integrity check ([TS-12](#ts-12-checksums-corruption-and-integrity-check)) hold page numbers but no snapshot. A transaction holds no page number between two tree read operations, and the pages of an old version are freed only by garbage collection, at a horizon past every snapshot that can read it ([TS-14](transactions-and-recovery.md#ts-14-mvcc)), so snapshots bound garbage collection only, through their own registry ([TS-14](transactions-and-recovery.md#ts-14-mvcc) Snapshot registry).
    - **Open.** Batch numbers persist across opens: the batch counter starts at the tail trunk's `max_batch` + 1. No reader exists at open, so every listed page is reusable. Open reads page 0 and the head and tail trunks, whatever the number of free pages, and checks that they agree: the tail ends the chain, only the head has taken entries, and the free page count covers both trunks' listed pages; a disagreement fails the open as corruption (FR-REC-003; `FreeList::load`). A trunk between them is checked when allocation reaches it, and by the integrity check ([TS-12](#ts-12-checksums-corruption-and-integrity-check)).
    - **No file shrink.** Freed pages are reused, so the file does not grow without bound; no requirement asks for a smaller file after mass deletes (NFR-SIMP-001).
    - **Registry** (`Readers`, `src/storage/freelist.rs:434-663`). The page-reuse registry and the snapshot registries of [TS-14](transactions-and-recovery.md#ts-14-mvcc) are instances of it. It has no fixed cap on registrations, so a read never waits for a slot (FR-TX-006):
      - a first block of 256 slots, each taken lock-free with a `SeqCst` compare-and-swap, then a `SeqCst` fence;
      - when one lap finds every slot of the first block taken, the registration takes a free slot of the overflow blocks, or appends a new block of 256 slots, under the overflow mutex. Overflow blocks are never removed; their slots are reused. Each overflow block is charged to the accountant ([TS-08](#ts-08-buffer-pool-and-memory-cap));
      - the horizon issues a `SeqCst` fence, reads the first block, then reads the overflow blocks under the overflow mutex. The mutex orders an overflow registration against the horizon, so that registration needs no fence. A `loom` model checks each block ([TS-30](quality-and-testing.md#ts-30-testing-and-conformance)).
    - **Underflow.** A delete never merges or redistributes pages. A page is freed only when it is empty:
      - it is removed from its parent, and its key range passes to its right sibling;
      - it is unlinked from its left sibling, keeps its right link and is marked deleted, so a reader that reaches it moves right ([TS-06](#ts-06-graph-layout));
      - an inner page left without children is freed the same way;
      - the root and the right-most page of each level are never freed, so the height of a tree never decreases.
    - **Build pages** (`src/storage/btree/bulk.rs:24-66`). A bottom-up build ([TS-18](catalog-and-indexes.md#ts-18-indexes-and-constraints), [TS-26](operations.md#ts-26-backup-restore-import-and-export)) takes its pages from the reserve in runs of consecutive pages. Each run is one short logged page-level commit that, under the commit latch and after the reuse fence of an undone batch ([TS-16](transactions-and-recovery.md#ts-16-commit-protocol) step 6 undo, item 3), raises `page_count` past the run and records the run in the build's record. A run has 64 pages, or an eighth of the pages the build has taken if that is more. The build writes the pages of a run with no latch held: no commit can take them, and an undo cannot return them to the reserve. A crash at any point leaves the build's pages owned by its record, never leaked. The install makes live, and each release step writes, pages whose images are not in the WAL, so both wait for a running backup ([TS-26](operations.md#ts-26-backup-restore-import-and-export) Exclusion); the runs do not.
      - **Release** (`Engine::release_build`, `src/storage/btree/bulk.rs:729-786`). Pages of a record that no tree uses are given back in short page-level commits: a range that ends at `page_count` returns to the reserve by lowering it; otherwise up to 1 018 pages at its end (one free-list trunk) get an empty-leaf image, written and synced, and then enter the free list. Every page below `page_count` therefore keeps a valid image ([TS-28](operations.md#ts-28-format-versioning-and-migration) migration reads them all). A release runs after an install, for the unused pages; when a build fails or its result is dropped; at open, for every record a crash left, before index builds restart, where ENOSPC or `MemoryLimit` leaves the record for a later release (`src/storage/engine.rs:726-762`); and at close, where a failed release on a usable database clears the clean-shutdown flag ([TS-11](transactions-and-recovery.md#ts-11-checkpoint)).
    - `data-<g>` grows in extents of 64 MiB, or 1 % of the file if that is larger. Each extent is reserved with `fallocate` before use; this extension is the only one.
    - Recovery ([TS-13](transactions-and-recovery.md#ts-13-recovery)) and restore ([TS-26](operations.md#ts-26-backup-restore-import-and-export)) extend the file the same way, before they write a page beyond its end. ENOSPC there fails the open or the restore; no database is open, so no reads are lost.
    - Before taking the commit latch, a committing transaction makes sure the reserve of unused pages covers its **estimate** ([TS-16](transactions-and-recovery.md#ts-16-commit-protocol) step 2):

      E = 2 × (⌈B / 4 KiB⌉ + T) + Σ<sub>t</sub> h<sub>t</sub> + Σ<sub>t ∈ D</sub> (h<sub>t</sub> + 1) + ⌈d / 1 018⌉

      - B: the batch's key and value bytes; T: the trees it writes; h<sub>t</sub>: the height of tree t; D: the trees it deletes from; d: its deletes.
      - 2 × (⌈B / 4 KiB⌉ + T) + Σ h<sub>t</sub>: splits leave pages about half full, and a split creates at most one page per level.
      - Σ<sub>t ∈ D</sub> (h<sub>t</sub> + 1): one split caused by deletes per tree ([TS-06](#ts-06-graph-layout)); a split creates at most one page per level, and two at the root.
      - ⌈d / 1 018⌉: new free-list trunk pages, counting one freed page per delete. A trunk holds 1 018 page numbers (8 KiB less a 48-byte header, 8 bytes each). A freed page never becomes a trunk (Free, above).
    - E is not a bound. One put or delete can split a full leaf and every level above it, and the overflow chains a batch frees are known only when it reads the old entries. When the reserve runs out during apply, the committer extends the file again under the commit latch; ENOSPC there is undone ([TS-16](transactions-and-recovery.md#ts-16-commit-protocol) step 6).
    - If an extension hits ENOSPC, that transaction fails and reads continue (FR-REC-007).
    - Checkpoints and eviction write only into reserved space.
  - **Create** fails, leaving everything unchanged, if `CONTROL` already exists (FR-DB-003). Otherwise it creates and locks `LOCK`, checks again that `CONTROL` does not exist, removes the leftovers (above), creates `data-1` with `sync_data`, and calls `sync_dir`. `data-1` holds the header page, the tree directory and the catalog tree with the default schema and default graph, written directly, not through the WAL ([TS-17](catalog-and-indexes.md#ts-17-catalog-and-statistics) Creation). It then writes `CONTROL` last, with redo point 0 ([TS-09](transactions-and-recovery.md#ts-09-wal-and-group-commit)), the clean-shutdown flag set, and the next catalog object identifier above the objects it creates (`Engine::create_tuned`, `src/storage/engine.rs:407-474`). `data-1` holds, besides the directory, one root leaf for each of: the catalog tree (tree 1), the statistics tree (tree 2), the default graph's node, edge and adjacency trees (trees 3 to 5) (`bootstrap`, `src/catalog/mod.rs:321`; `Datafile::create`, `src/storage/datafile.rs:161`), and, from format version 2, the garbage tree ([TS-14](transactions-and-recovery.md#ts-14-mvcc) Garbage collection), the default graph's degree tree ([TS-17](catalog-and-indexes.md#ts-17-catalog-and-statistics) Degree tree) and the trees of its node-label and edge-type lookup indexes ([TS-18](catalog-and-indexes.md#ts-18-indexes-and-constraints) Default lookup indexes). The identifiers of these four trees are fixed at create (rmp #75): the garbage tree is tree 6, the default graph's degree tree tree 7, and the trees of its node-label and edge-type lookup indexes trees 8 and 9 (`GARBAGE_TREE`, `DEFAULT_DEGREE_TREE`, `DEFAULT_LOOKUP_TREES`, `src/catalog/mod.rs`), so the first tree a later commit creates is tree 10. Format version 2 creates them empty. The catalog tree holds the definitions of the two lookup indexes, ONLINE, with catalog object identifiers 3 and 4 (`DEFAULT_LOOKUP_IDS`, rmp #82), so the next catalog object identifier after create is 5. The garbage tree and the degree tree get their content and use with their own tasks; until then the integrity check accepts them as reserved trees. The first `sync_dir` ensures `CONTROL` can never be durable while `data-1` is not. Create writes no WAL segment; the WAL writer creates the first one ([TS-09](transactions-and-recovery.md#ts-09-wal-and-group-commit)). A location is a database exactly when `CONTROL` exists.
    - **Atomic `CONTROL` creation.** Create and restore ([TS-26](operations.md#ts-26-backup-restore-import-and-export) step 5) write both slots to `CONTROL.tmp`, call `sync_data`, rename it to `CONTROL`, and call `sync_dir` (`write_new`, `src/storage/control.rs:130-144`). A failure or a crash at any point leaves either no `CONTROL` or a complete, synced one. An existing `CONTROL.tmp` is replaced.
- **Satisfies**: FR-STO-001, FR-STO-002, FR-STO-003, FR-DB-003, FR-DB-004, FR-REC-003, FR-REC-007, FR-REC-008, FR-OPS-004, FR-OPS-011, FR-TYPE-003, FR-LIM-003, FR-LIM-007, FR-LIM-008.
- **Evidence**:
  - Default page sizes: PostgreSQL 8 KiB; Neo4j `PAGE_SIZE = 8192` (R-NEO `community/io/.../pagecache/PageCache.java:51`); InnoDB 16 KiB; SQLite and Kuzu 4 KiB (R-KUZU `CMakeLists.txt:114`). M-LAYOUT ran on 8 KiB pages.
  - Two checksummed commit slots in the file header: redb (`docs/design.md` l.30-60, [P-STO](../evidence/research/research-01-storage.md) §Q9). PostgreSQL keeps `pg_control` within 512 bytes (P-STO §Q9).
  - PostgreSQL extends relation files with `posix_fallocate` in the session that needs the space, and reports ENOSPC there with "Check free disk space" (R-PG `src/backend/storage/smgr/md.c:529-536, 596-629`; `src/backend/storage/file/fd.c:2396-2425`).
  - Overflow threshold. PostgreSQL moves values out of line when a tuple exceeds the size at which four fit on a page (`TOAST_TUPLES_PER_PAGE = 4`, R-PG `src/include/access/heaptoast.h:23-26, 46-48`). SQLite caps a cell's local payload at 64/255 of the usable page (R-SQLITE `src/btree.c:3458-3471`). Both keep at least four entries per page.
  - Key size. PostgreSQL limits a B-tree item to a third of the page so that three items fit on every page (R-PG `src/include/access/nbtree.h:157-169`). LMDB also fixes a maximum key size (R-LMDB `libraries/liblmdb/mdb.c:713, 12685`).
  - Recovery extends the file. PostgreSQL redo extends a relation when a logged page lies beyond its end, "in recovery only" (R-PG `src/backend/access/transam/xlogutils.c:525-543`). SQLite's checkpoint gives the file a size hint before writing pages beyond its end (R-SQLITE `src/wal.c:2378`).
  - Header page and directory. SQLite page 1 holds the first free-list trunk page (R-SQLITE `src/btreeInt.h:68-69`) and is the root of the schema tree, which maps names to root pages (`src/sqliteInt.h:1285`). A root split keeps the root in place (`src/btree.c:9060-9068`, `balance_deeper`). LMDB's meta page holds the free-page tree and the main tree, which maps names to tree roots (R-LMDB `libraries/liblmdb/mdb.c:1377, 12331-12341`). redb's header holds the root of its table tree, which maps names to table roots (R-REDB `docs/design.md:16, 132`).
  - Page count. SQLite's file header holds the database size in pages at offset 28 (R-SQLITE `src/btreeInt.h:67`). InnoDB's space header, on the first page of the space, holds `FSP_FREE_LIMIT`, at and above which pages are free by definition (R-INNO `include/fsp0fsp.h:128-130, 141-146`).
  - Flat files. SQLite names its WAL by appending `-wal` to the database path, so the WAL lies beside the database (R-SQLITE `src/pager.c:4979-4984`). A redb database is one file (R-REDB `docs/design.md:14`).
  - Atomic `CONTROL` creation. PostgreSQL's `durable_rename` fsyncs the file, renames it, then fsyncs the file and its directory, so that a crash leaves "no mixed state or truncated files" (R-PG `src/backend/storage/file/fd.c:762-783`).
  - Leftovers. PostgreSQL removes leftover temporary files at postmaster startup (`RemovePgTempFiles`, R-PG `src/backend/storage/file/fd.c:3300-3321`, called at `src/backend/postmaster/postmaster.c:1332`).
  - Spill folder. PostgreSQL keeps temporary files in the directory `pgsql_tmp` (R-PG @ `71e406c` `src/include/common/file_utils.h:63`), creates it when a temporary file first needs it and ignores the error if it exists (`fd.c:1815-1828`), removes its files at start (`RemovePgTempFiles`, `fd.c:3324`), and has no temporary-file quota by default (`temp_file_limit = -1`, `src/backend/utils/misc/postgresql.conf.sample:182`). Its sort writes runs as logical tapes in temporary files (`src/backend/utils/sort/logtape.c:4-6`).
  - Free list without a memory set. redb keeps a "pending free tree: mapping from transaction ids to the list of pages they freed" (R-REDB @ `2007711` `docs/design.md:15`) and reuses a freed page "only after all read transactions that could reference it have completed" (`design.md:392-394`). SQLite's free list is a chain of trunk pages on disk (R-SQLITE `src/btreeInt.h:206-215`, as cited in `src/storage/freelist.rs:5-7`), and its file header holds the first trunk and the number of free pages (offsets 32 and 36; R-TURSO @ `1ce6968` `core/storage/sqlite3_ondisk.rs:334-336`); its allocator reads the trunk when it takes a page (`core/storage/pager.rs:5746-5790`). LMDB keeps free pages in a tree keyed by the freeing transaction and reads only the records older than its oldest reader (R-LMDB @ `ba47717` `libraries/liblmdb/mdb.c:2651-2665, 2808-2830`); redb drains its freed-pages table in key order up to its oldest reader (R-REDB @ `2007711` `src/transactions.rs:2311-2375`). lpg's trunks keep that order, and `max_batch` gives each trunk the key of its newest entry.
  - Missing data file. PostgreSQL reports an error when the first segment of a relation is missing, and never creates one in its place (R-PG `src/backend/storage/smgr/md.c:665-697`).
  - Underflow. PostgreSQL deletes only empty pages: merging "might miss the items" in a concurrent scan; it never deletes the right-most page of a level, so height never decreases (R-PG `src/backend/access/nbtree/README:234-241, 247-253, 365-367`).
  - Reuse. PostgreSQL recycles a deleted page only when "there is no possible scan or search that has a reference to it" (R-PG `src/backend/access/nbtree/README:386-391`). LMDB reuses freed pages only below its oldest reader (R-LMDB `libraries/liblmdb/mdb.c:2640-2656, 2802-2812`). redb reuses a freed page "only after all read transactions that could reference it have completed" (R-REDB `docs/design.md:388-389`). The rule uses batch numbers (`free_page`, `src/storage/btree/write.rs:813-817`).
  - Registry without a fixed cap. crossbeam-epoch 0.9.18 registers participants in a list that every epoch advance scans (`src/internal.rs:158, 235, 316-330`). Turso's MVCC keeps its running transactions in a growable map whose minimum begin timestamp is the collector's low-water mark (R-TURSO @ `8cc059b` `core/mvcc/database/mod.rs:4390, 7750-7762`).
- **Rejected**:
  - A `wal-<g>/` directory (PostgreSQL `pg_wal`, R-PG `src/include/access/xlog_internal.h:148`; RocksDB `Env::CreateDir` and `CreateDirIfMissing`, R-ROCKS `include/rocksdb/env.h:360-365`, used for the WAL directory at `db/db_impl/db_impl_open.cc:2687`): each segment would need a `sync_dir` of a second directory, and migration would need `remove_dir` for the old generation (user decision 2026-10-02). `tmp/` needs neither: it is never synced and never removed.
  - Spill files at the root of the location (the earlier `sort-temp-*` files): the spill files must be in a subfolder (user decision 2026-12-10, FR-LIM-008).
  - Anonymous temporary files outside the location (the `tempfile` crate): they bypass the storage abstraction (FR-STO-002).
  - A disk quota for spill files: no requirement sets one; PostgreSQL's default is none (Evidence).
  - An in-memory set of free pages (the earlier rule): 8 bytes per free page, outside the cap.
  - A free-page bitmap with a summary: it still needs a separate structure for pages freed but not yet reusable.
  - A free-space map of partly filled pages (PostgreSQL FSM, R-PG @ `71e406c` `src/backend/storage/freespace/README:6-19`): B+tree allocation takes whole pages.
  - File shrink by relocating pages (SQLite auto-vacuum) or by truncating trailing free pages (PostgreSQL after VACUUM): structure for no stated requirement (NFR-SIMP-001).
  - Replacing `CONTROL` by rename at each checkpoint: it creates a file, which can hit ENOSPC outside any transaction.
  - Growing the file when a checkpoint or eviction first writes a page: ENOSPC would then hit background work and make the database unusable, which FR-REC-007 forbids.
  - One file per graph or per tree: more files to sync, rename and back up, for no requirement.
  - Tree roots or the free-list head in `CONTROL`: `CONTROL` is written only at checkpoints and is not logged, so a commit's change to them would not be atomic with the commit.
  - Moving roots (PostgreSQL metapage, LMDB, redb): the directory would change at every root split.
  - Tagging freed pages with commit timestamps and registering snapshots (PostgreSQL recycles a page when its deletion XID is no longer visible to any snapshot, R-PG @ `1f22453` `src/include/access/nbtree.h:292-315`): undone batches and internal batches would need a second counter and a timestamp of their own, and the index builder's registration would also hold old versions, which [TS-18](catalog-and-indexes.md#ts-18-indexes-and-constraints) excludes.
  - Counting one split per delete in the estimate (the worst case): the reserve would grow by up to (height + 1) pages per delete and stay in the file, which never shrinks, while deletes rarely split and an overrun is handled at apply.
  - Merging or redistributing underfull pages (LMDB below 25 % fill, R-LMDB `mdb.c:1136-1139, 10335-10348`; SQLite at less than one third full, R-SQLITE `src/btree.c:9175-9179`): moving entries across page boundaries can make a concurrent scan miss or repeat them.
  - Keeping only a value prefix inline (SQLite): two places to read one value, for no requirement.
  - Keys in overflow pages (SQLite index trees): inner pages and high keys would then need overflow reads during descent.

## TS-06 Graph layout

- **Decision**:
  - Each graph has three B+trees:
    - **Node tree**, keyed by `node_id`: label tokens and properties ([TS-21](values-and-types.md#ts-21-values-and-types)).
    - **Edge tree**, keyed by `edge_id`: source, target, type and properties.
    - **Adjacency tree**, keyed `(node_id, direction, edge_type, neighbour_id, edge_id)`, with two entries per edge (OUT at the source, IN at the target).
  - **Stamps** ([TS-14](transactions-and-recovery.md#ts-14-mvcc)): two optional commit timestamps per entry, `created_ts` and `deleted_ts`.

    | Trees | Entry | `created_ts` field | `deleted_ts` |
    |---|---|---|---|
    | adjacency, index, catalog except tokens | immutable | the commit that inserted it | the commit that deleted it |
    | node, edge | record, mutable | `version_ts`: the commit that wrote the newest version | the commit that deleted the element |
    | any stamped tree | version entry, immutable | the `created_ts` of the replaced version | the `deleted_ts` of the replaced version if it had one, else the commit that replaced it |
    | tree directory, free list, side trees, statistics tree, garbage tree, degree trees, token entries | not stamped | — | — |

    The before-image of a creation is "absent": no older entry is visible, so a snapshot older than the creation does not see the element.
  - **Version entries** (design D1, [M-S8D](../evidence/sprint-8/03-storage-core-design.md); the choice is [TS-14](transactions-and-recovery.md#ts-14-mvcc) Old versions). The old versions of an entry are entries of the same tree, placed right after it:
    - **Current entry**: key `base_key`, the newest committed value, its stamps.
    - **Version entry**: key `base_key ‖ BE64(u64::MAX − r)`, where `r` is the `commit_ts` of the commit that replaced it, so the newest version sorts first; value: the replaced value, byte for byte, or the replaced value's overflow reference; stamps `(created_old, deleted_old)` when the replaced entry was delete-stamped (a re-put), else `(created_old, r)`. A version keeps the visibility interval it had: a snapshot between a delete and a re-put reads the key as absent, as before the re-put (rmp #77). PostgreSQL likewise keeps a deleted tuple's interval: an update of a tuple whose deleter committed is refused (`TM_Deleted`, R-PG @ `71e406c` `src/backend/access/heap/heapam_visibility.c:623-630`, `HeapTupleSatisfiesUpdate`), so a row inserted again is a new tuple and the old one keeps its `xmax`.
    - **Which writes create one.** A stamped put over an existing entry: a record update, and a re-put of an index or catalog key over its delete-stamped entry. A delete only sets `deleted_ts` on the current entry; a creation creates none.
    - **Key space.** Version entries sort right after their base key and before every other base key exactly when the base keys of the tree are prefix-free: if `k' > base` and `base` is not a prefix of `k'`, they differ at a position inside `base`, so `k' > base ‖ x` for every `x` ([TS-05](#ts-05-files-and-pages) Key size).
    - **Overflow.** A version entry takes over the replaced value's overflow chain; nothing is copied. The new current value gets a new chain. Garbage collection frees the chain with the version entry ([TS-14](transactions-and-recovery.md#ts-14-mvcc) Garbage collection).
    - **Snapshot read** of base key `k` at snapshot `s`: seek `k`, read the entries whose key has base `k` in key order (the current entry, then the versions from newest to oldest), and return the first one visible to `s` (created ≤ `s` < deleted, deleted 0 meaning never); none visible means absent. An update's versions are usually in the same leaf as the current entry, so the read costs no extra page access.
    - **Scans** group entries by base key and return at most one visible entry per base key. A raw tree scan without a snapshot (`Store::scan_prefix_stamped`, `Store::scan_range_stamped`: the index build's element scan, the graph checks, the catalog reads) skips version entries; only the seed scan of garbage collection and the integrity check read them (`Store::scan_prefix_all`, `src/storage/check.rs`). A scan that starts inside the version entries of a base key below its start (a chunk resuming at `k ‖ 0`) skips them.
    - **Apply order** (under the commit latch). An update of `k` by commit `c`: read the current entry; insert the version entry `k ‖ BE64(u64::MAX − c)` with the old value and the stamps above; then overwrite the current entry with the new value and `created = c`. A concurrent reader with snapshot `s < c` always finds a visible entry: before the overwrite the current entry is visible, with the same value as the version entry; after it, the version entry is.
  - **Compressed leaves from the start**, in every tree:
    - entries are sorted; every 16th entry is a restart point holding its full key;
    - in the adjacency tree, the other entries store their key fields as deltas from the previous key, with integers as varints (M-LAYOUT layout B);
    - in every other tree, whose keys are byte strings, the other entries store the length of the prefix shared with the previous key, the length of the rest of the key, and the rest; both lengths are varints;
    - `created_ts` is omitted once the entry is visible to every snapshot ("frozen"), and `deleted_ts` is omitted while the entry is live.
  - **A delete can split a leaf.** Removing an entry moves every later entry one position earlier, so each later restart point becomes a different entry, which then stores its full key instead of a suffix. The leaf can therefore grow; if it no longer fits, it splits as for a put.
  - **Stamp encoding.** Each leaf entry has a `tag` varint (`src/storage/btree/node.rs:20-33`). Bit 0 marks a value in an overflow chain, bit 1 a present `created_ts`, bit 2 a present `deleted_ts`, bit 3 a version entry; the value length is `tag >> 4`. Present stamps follow the tag as varints, `created_ts` first. Unstamped trees never set bits 1 to 3.
    - Bit 3 and the shift of 4 belong to format version 2 ([TS-28](operations.md#ts-28-format-versioning-and-migration)). Format version 1 had no bit 3 and a shift of 3.
    - Version entries are written since rmp #77 (`Apply::keep_version`, `src/storage/btree/write.rs`); from rmp #75 until then the decoder treated an entry with bit 3 as malformed.
  - **Fill.** Bulk-built leaves are filled to 90 %. When the right-most leaf of any tree splits, the left page is left 90 % full. There is no per-tree setting.
  - **Concurrent readers** (Lehman and Yao's B-link tree):
    - every page holds a high key, the upper bound of its keys, and a link to its right sibling;
    - a reader holds at most one page latch at a time; when its key is above a page's high key, or the page is marked deleted ([TS-05](#ts-05-files-and-pages)), it follows the right link;
    - a scan copies the matching entries of one leaf under its latch, records that leaf's right link, releases the latch, and continues at the recorded link;
    - a scan keeps its position in the key space: the highest high key of the leaves it has passed. On each later leaf it takes only keys at or above that position (`scan_prefix_stamped`, `scan_from`, `src/storage/btree/mod.rs:693-705, 730-782`; `Copied::take`, `mod.rs:915-965`). A freed page gives its key space to its right sibling ([TS-05](#ts-05-files-and-pages) Underflow), so a leaf the scan reaches later can hold keys inserted behind it; without the position, the scan would return them out of order (FINDING 75 on rmp task #14);
    - the committer splits a page under its exclusive latch: it fills the new right page, links it, and only then latches the parent to insert the separator, holding the child latch until it has the parent latch.

    A key present and unchanged for a whole read operation is returned exactly once. A tree read takes no snapshot, so it may see a concurrent commit in part, and before that commit is durable or published (`Store::scan_prefix`, `src/storage/btree/mod.rs:662-691`). A transaction sees neither: it compares the stamps of each entry with its snapshot and, for an entry replaced after it, reads the version entry that follows, which the committer inserts before it overwrites the current entry (Version entries, above; [TS-14](transactions-and-recovery.md#ts-14-mvcc) Cursors).
  - **Expansion.** Expanding a node is one descent plus a sequential leaf scan of the `(node_id, direction, edge_type)` prefix.
- **Satisfies**: NFR-PERF-003, NFR-PERF-004, NFR-PERF-005, FR-STO-001, FR-STO-003, FR-TX-006, FR-LIM-005, FR-TYPE-003, BR-TYPE-001, FR-CAT-001.
- **Evidence**: measured ([M-LAYOUT](../evidence/layout-bench/results.md)) on the reference hardware, 8 KiB pages, synthetic Zipf and uniform graphs. Layouts are ranked by NFR-PERF-004's criteria, in its order.
  - **Layouts measured.** A, fixed-width adjacency tree; B, the same tree with compressed leaves; C, per-node blocks; D, Neo4j-style record chains; F and G, CSR, fixed and compressed.
  - **First criterion: device I/O and space at 1–10 % cache.**
    - At 25 %, 10 % and 1 % cache, B read the fewest device bytes of the MVCC-capable layouts A–D in 60 of 60 cells. A read 1.18–9.85× more than B. Record chains read 9.5–4 567× more and node blocks 1.38–7.06× more.
    - B used 46–61 B/edge in total and 18–33 B/edge for adjacency; A used 130–162 B/edge, 2.6–2.8× more.
    - At 10 M nodes / 100 M edges, B has height 4 and 19.7 B/edge of adjacency. It bulk-loads at 1.88 M edges/s with a 1 GiB build cache. At 10 % cache a uniform 1-hop reads 6.7 KiB in 78.7 µs.
  - **Second criterion: CPU when fully resident.**
    - B needs 1.2–1.85× A's time per traversal; node blocks (C) need 0.20–0.51× B's.
    - A single-edge insert costs 3.8–4.7 µs against A's 2.3–2.8 µs, and a delete 4.6–5.0 µs against 2.4–2.6 µs.
    - B wins the first criterion, so the second does not change the choice.
  - **CSR (F, G).** It holds one snapshot, with no stamps and no in-place update, so it fails MVCC compatibility. At 1 % cache, G read as much as B or more in 16 of 20 cells.
  - **References.**
    - Neo4j record chains: node 15 B, relationship 34 B with pointers for both endpoints; identifiers are file offsets and are reused (R-NEO `record-storage-engine/.../NodeRecordFormat.java:32`, `RelationshipRecordFormat.java:31-35`).
    - Neo4j's newer block format keeps adjacency per node, with a B+tree sorted by type and direction for dense nodes (Operations Manual, "Store formats"; P-TX §L1.1).
    - Kuzu's columnar CSR allows one write transaction at a time (R-KUZU `src/transaction/transaction_manager.cpp:35-38`).
    - Memgraph keeps adjacency in memory (R-MG `src/storage/v2/vertex.hpp`).
    - Shared-prefix keys with a restart point every 16 entries: LevelDB blocks (R-LEVELDB `table/block_builder.cc:5-22`; `block_restart_interval = 16`, `include/leveldb/options.h:106`).
    - Stamps beside the key: LevelDB packs a 56-bit sequence number and an 8-bit value type (value or deletion) into one 64-bit tag after each key (R-LEVELDB `db/dbformat.cc:15-19`, `db/dbformat.h:54, 67`).
    - An "absent" before-image for a creation: Memgraph's first delta of a new object is `DELETE_OBJECT` (R-MG @ `847e224` `src/storage/v2/mvcc.hpp:237-242`).
    - A delete that needs new pages: InnoDB reserves file space before a pessimistic delete "so that the node pointer updates will not fail because of lack of space" (R-INNO `btr/btr0cur.cc:4686-4697`, `btr_cur_pessimistic_delete`).
    - Right-most leaf split. PostgreSQL leaves the left page fillfactor full whenever the right-most leaf of any B-tree index splits, default 90 (R-PG `src/backend/access/nbtree/nbtsplitloc.c:95-100, 287-291`; `src/include/access/nbtree.h:201`). SQLite's `balance_quick` applies to every rowid table when a row is appended to the right-most leaf (R-SQLITE `src/btree.c:9217-9238`).
    - Concurrent readers. PostgreSQL implements Lehman and Yao's right links and high keys (R-PG `src/backend/access/nbtree/README:17-29`), holds one read latch at a time and couples latches only when moving right or up (`README:106-110`), and makes a scan follow the right link recorded when it read the page (`README:88-101`).
    - Scan position. PostgreSQL's scan relies on items never moving across pre-existing page boundaries (R-PG `src/backend/access/nbtree/README:95-98`), while its page deletion makes the deleted page's key space belong to its right sibling (`README:250-253`). FINDING 75 attributes PostgreSQL's protection against the keys this exposes to its MVCC snapshot; the cited lines do not state it (not confirmed). lpg's tree scan reads physical entries with no snapshot; transactions apply theirs to the stamps it passes ([TS-14](transactions-and-recovery.md#ts-14-mvcc); `src/storage/btree/mod.rs:676-679`), so the scan needs its own position. Measured with 16 concurrent copies (FINDING 75): before the fix, 39 of 48 runs failed, each with keys out of order; after it, 0 of 160; test `a_scan_skips_keys_inserted_behind_it_into_a_range_freed_pages_gave_away` (`src/storage/btree/tests.rs:589`) fails with the fix reverted.
  - **Limits of M-LAYOUT** ("Limits of the method"):
    - one host and one device; synthetic graphs without properties;
    - misses were read with `O_DIRECT` and no read-ahead, while TS-08 reads through the operating-system cache, so I/O under kernel read-ahead is unmeasured;
    - a single-threaded pool without latches, WAL or checksums. In lpg, page writers are the single committer under the commit latch ([TS-16](transactions-and-recovery.md#ts-16-commit-protocol)), the index builder and the fast load; readers run concurrently with them. That concurrency was not measured;
    - the 100 M point covers B and G with bulk load only.
- **Crates**: indradb 5.0.0 and cozo 0.7.6 encode graphs as sorted key-value entries (MPL-2.0; 41 k and 115 k downloads): study only. No crate offers a paged graph layout usable here.
- **Rejected**:
  - Fixed-width leaves (A): 2.6–2.8× larger, and more device bytes in every cache-pressure cell.
  - Record chains (D): device bytes, about 5 existing records rewritten per insert, and both endpoints locked exclusively.
  - Per-node blocks (C): more device bytes and 2.2–2.8× larger; fastest only when fully resident.
  - CSR as the primary store: one snapshot; no MVCC; no concurrent writers.
  - Memgraph's in-memory adjacency: fails FR-STO-001.
  - Reserving the stamp encoding before MVCC: it fixes now a format whose use is not yet built (NFR-SIMP-001). If a release falls between the two, the change is a format migration ([TS-28](operations.md#ts-28-format-versioning-and-migration)).
  - A per-tree fill setting: no requirement needs one (NFR-SIMP-001).
  - Latch coupling on the way down (crabbing): a reader would hold a parent while it waits for a child, and the committer holds the child while it waits for the parent, which can deadlock (R-PG `README:106-110`).

## TS-07 Element identifiers

- **Decision**:
  - One 64-bit counter per database serves nodes and edges in every graph. It is monotonic, never reused, and kept below 2^63.
  - Its high-water mark is stored in each WAL commit frame and in `CONTROL` ([TS-05](#ts-05-files-and-pages)), and recovery takes the highest. The commit-timestamp, catalog-object and token counters follow the same rule.
  - **Drawing.** Element, catalog-object and token identifiers are drawn from in-memory atomic counters when the write that needs them enters the write set ([TS-14](transactions-and-recovery.md#ts-14-mvcc)). Under the commit latch, each commit records the counters' current values as its high-water marks (`Ids`, `src/tx/commit.rs:55-66`).
    - An identifier drawn by a transaction that aborts is skipped: the counters never decrease while the database is open.
    - After a crash, the counters restart from the high-water marks of durable commits ([TS-13](transactions-and-recovery.md#ts-13-recovery) step 6). An identifier drawn by a transaction whose commit was not durable can then be drawn again; it never identified a committed element, so no element identifier is reused (BR-TYPE-001).
  - The Bolt `element_id` is the decimal text of the identifier, and the legacy integer `id` field is the same value.
  - Backup, restore and migration copy identifiers unchanged. Import assigns new ones ([TS-26](operations.md#ts-26-backup-restore-import-and-export)).
- **Satisfies**: FR-TYPE-003, BR-TYPE-001, BR-TYPE-002, FR-IMP-005, FR-BOLT-001.
- **Evidence**:
  - Neo4j reuses the identifiers of deleted elements ([S11] of the functional specification), which BR-TYPE-001 forbids. Bolt carries `element_id` from version 5.0 (D-SS).
  - Drawing at write time. Neo4j allocates an entity's identifier when the transaction reserves it, marks it used at commit, and marks it unallocated, for reuse, when the transaction rolls back (R-NEO `community/id-generator/.../IdGenerator.java:206-216`). PostgreSQL sequences hand out values outside transaction control; "In the event of crash we can lose (skip over) as many values as we pre-logged" (R-PG @ `1f22453` `src/backend/commands/sequence.c:52-58`).
- **Rejected**:
  - One counter per graph: the same value would identify elements in two graphs.
  - Drawing identifiers at commit: a transaction's own statements need the identifier of an element they create before the transaction commits.
  - Returning the identifiers of an aborted transaction for reuse (Neo4j): it needs a free list of identifiers, while skipping them needs nothing (NFR-SIMP-001).
  - Identifiers equal to record positions (Neo4j): reuse would be needed to reclaim space.

## TS-08 Buffer pool and memory cap

- **Decision**:
  - **Cache slots.** Each cache slot is a `Box<[u8]>` of one page behind a `std::sync::RwLock` latch. The page table is sharded, and each cache slot has an atomic pin count and an atomic usage count.
  - **Eviction.** A clock sweep with a usage cap of 5. Before a dirty cache slot is written, its page LSN must be durable in the WAL. Cache slots are written only by eviction, by the cleaner and by checkpoints, always into reserved space ([TS-05](#ts-05-files-and-pages)).
  - **Cleaner** (design D10, [M-S8D](../evidence/sprint-8/03-storage-core-design.md)). Thread `lpg-cleaner` ([TS-02](architecture.md#ts-02-async-api-and-threading)) keeps a reserve of F clean, unpinned, unmapped cache slots on a free list. It runs its own clock hand: it writes dirty slots whose page LSN is durable, then unmaps slots whose usage is 0. It wakes when the free list falls below F, and at least every 200 ms. A thread that misses takes a slot from the free list first; the synchronous sweep remains the fallback. A write error sets the unusable latch, as any write failure does ([TS-12](#ts-12-checksums-corruption-and-integrity-check)).
    - F = clamp(5 % of the slots, 30, 100 000) is provisional. It was first seen in Neo4j, which is study-only, and no non-GPL origin was found for it, so the cleaner's task (rmp #84) fixes it by measurement (licence rule, user decision 2026-12-10). The 200 ms period is PostgreSQL's.
  - **Ring for bulk scans** (design D10). A cursor in bulk mode ([TS-14](transactions-and-recovery.md#ts-14-mvcc) Cursors) uses a ring of 32 slots (256 KiB of 8 KiB pages). A page it loads enters the ring with usage 0. On its next miss the cursor reuses its oldest ring slot if that slot is unpinned and clean, or dirty with a durable page LSN, which it writes first; otherwise it drops that slot from the ring and takes a normal victim. A hit on a page outside the ring does not raise that page's usage. Bulk mode serves whole-tree scans: the integrity check, the distinct-key job, the garbage tree, projection builds and export.
  - **I/O.** Positional `read_at` and `write_at` through the storage trait ([TS-03](interfaces.md#ts-03-storage-abstraction)), using the operating-system cache. No mmap.
    - **Direct I/O is deferred** (design D10). Its benefit is throughput and memory headroom, which needs measurement on persistent storage; it needs page-aligned cache slots (`#[repr(align(4096))]`, which needs no `unsafe`), a pool change with no correctness benefit. Pages the kernel caches for `pread` and `pwrite` are not mapped into the process, so they are not part of its resident memory; a memory cgroup does count them ("Userland memory - page cache and anonymous memory", Linux cgroup v2 documentation, "Memory", <https://docs.kernel.org/admin-guide/cgroup-v2.html>, checked 2026-12-10). This is a deployment note, not a use of the cap.
  - **Memory accountant.** One per database, an atomic byte budget equal to the memory cap. The cap is a required argument of create and open; there is no default (FR-LIM-003). Every memory structure of the crate is charged to it, or has a size that does not depend on the data (Outside the cap, below) (design D13).

    | User | Bound | Specified in |
    |---|---|---|
    | Cache slots and page table; the cleaner's free list and the rings are slots of the pool | `cap / 8 KiB` slots | above |
    | WAL group buffers | the open group's and the writer's: together the smaller of 1 MiB and a sixteenth of the cap, at least 4 frames each, reserved once at open | [TS-09](transactions-and-recovery.md#ts-09-wal-and-group-commit) |
    | Recovery | the pool, one frame and one record buffer | [TS-13](transactions-and-recovery.md#ts-13-recovery) |
    | Write sets | Q in memory, plus one buffer per run, at most 8 runs | [TS-14](transactions-and-recovery.md#ts-14-mvcc) |
    | Lock table | one entry per lock; bounded per transaction by escalation | [TS-15](transactions-and-recovery.md#ts-15-serializable-isolation-and-write-locks) |
    | Read sets | merging | [TS-15](transactions-and-recovery.md#ts-15-serializable-isolation-and-write-locks) |
    | Committed write-key sets and their summaries | Qw, plus summaries whose size depends on the number of trees | [TS-15](transactions-and-recovery.md#ts-15-serializable-isolation-and-write-locks) |
    | Overflow blocks of the snapshot and page-reuse registries | one block of 256 slots per 256 concurrent registrations | [TS-05](#ts-05-files-and-pages) Registry |
    | Garbage-collection chunk | 1 024 entries | [TS-14](transactions-and-recovery.md#ts-14-mvcc) |
    | Catalog cache, token maps, statistics map | the schema; token maps grow with distinct names | Caches, below |
    | Transaction cursors | one leaf and one value each, charged to the statement | [TS-14](transactions-and-recovery.md#ts-14-mvcc) Cursors |
    | Small-path commit batch, page copies, derived writes | at most one eighth of the slots in entries | [TS-16](transactions-and-recovery.md#ts-16-commit-protocol) |
    | Large-path streams | sorter workspace, run buffers | [TS-16](transactions-and-recovery.md#ts-16-commit-protocol) |
    | Spill-file buffers | 64 KiB per file being written, one block per open reader | [TS-05](#ts-05-files-and-pages) Spill files |
    | Operator workspaces: sort, aggregation, distinct, write spools, import maps, projection build sorters, algorithm output spools | Q_op each | [TS-20](query-engine.md#ts-20-binder-planner-and-execution) Memory |
    | Algorithm per-node and per-worker state; class-C structures | `c_alg × N`, or the entry's bound | [TS-25](algorithms.md#ts-25-graph-algorithms) Memory |
    | Rows returned by procedures | until their batch is returned | [TS-24](interfaces.md#ts-24-procedures-functions-metrics-and-events) |

    - **Quotas.** Q = min(64 MiB, cap / 8) for a write set; Qw = cap / 32 for the committed write-key sets; Q_op = min(64 MiB, cap / 16) for each operator workspace. All three are provisional, to be fixed by measurement, as the pool minimum below. 64 MiB is PostgreSQL's default for `logical_decoding_work_mem` and `maintenance_work_mem` (R-PG @ `71e406c` `src/backend/utils/misc/postgresql.conf.sample:149, 151`); the divisor 16 is DuckDB's minimum reservation divisor for temporary memory (R-DUCK @ `7d751a9` `src/include/duckdb/storage/temporary_memory_manager.hpp:86`). Q_op ≤ cap / 16 bounds how much of the pool one operator can evict.
    - When a reservation fails, the pool evicts clean cache slots, then dirty cache slots whose WAL is durable. If the reservation still fails, a spillable user spills ([TS-14](transactions-and-recovery.md#ts-14-mvcc) write sets, [TS-20](query-engine.md#ts-20-binder-planner-and-execution) Memory; FR-LIM-008); any other user fails the statement that asked, or the commit for a reservation made under the commit latch (FR-LIM-001).
    - **Page copies** ([TS-16](transactions-and-recovery.md#ts-16-commit-protocol) step 6): one page for each existing page a small-path commit changes, held only while step 6 runs. Their number is not known in advance, so nothing is reserved up front: a refused reservation, for a copy or for a cache slot, fails that commit and undoes its changes, and the commit is retried on the large path ([TS-16](transactions-and-recovery.md#ts-16-commit-protocol) Large path).
    - The pool never shrinks below a minimum, provisionally 1 % of the cap, to be fixed by measurement.
    - **Outside the cap.** Only structures whose size does not depend on the data: the first block of each registry; the WAL segment map, bounded by the volume trigger ([TS-11](transactions-and-recovery.md#ts-11-checkpoint)); the fixed parse and write buffers of import and export ([TS-26](operations.md#ts-26-backup-restore-import-and-export)); and the 1 MiB copy buffer of backup, restore and migration. Restore and migration run with no open database, so no accountant exists for them ([TS-26](operations.md#ts-26-backup-restore-import-and-export), [TS-28](operations.md#ts-28-format-versioning-and-migration)). The operating-system cache is outside the process (I/O, above).
    - **Bound.** The accountant's peak never exceeds the cap, and neither it nor the process's peak heap grows with the size of the database. The RAM-bound test checks both ([TS-30](quality-and-testing.md#ts-30-testing-and-conformance) Memory).
  - **Caches** (design D10). None has a time-to-live.

    | Cache | Replacement | Invalidation | Charged |
    |---|---|---|---|
    | Buffer pool | clock; ring for bulk cursors | none: one copy of each page; dirty pages written after their WAL is durable | yes |
    | Catalog cache | none: fully resident | written through at apply, under the commit latch | yes |
    | Token maps | none: resident, append-only | written through at token creation | yes |
    | Statistics map | none: resident | written through at apply; saved at checkpoints; replayed by deltas ([TS-17](catalog-and-indexes.md#ts-17-catalog-and-statistics)) | yes |
    | Degree, garbage and free-list data | through the pool | pages | — |

    There is no plan cache ([TS-20](query-engine.md#ts-20-binder-planner-and-execution) Planner).
  - **Giant graphs.** With the cache at 1–10 % of the data, B+tree inner pages (about 0.5 % of a tree in M-LAYOUT) stay resident under the clock sweep, so a typical expansion costs about one leaf miss (M-LAYOUT: 0.8–1.2 misses per uniform 1-hop at 100 M edges).
- **Satisfies**: FR-STO-001, FR-LIM-001, FR-LIM-003, FR-LIM-005, FR-LIM-006, FR-LIM-007, FR-LIM-008, FR-ALG-004, NFR-SAFE-001, NFR-PERF-005.
- **Evidence**:
  - Clock sweep: PostgreSQL (R-PG `src/backend/storage/buffer/README:175`) and Neo4j usage counts (R-NEO `io/.../impl/muninn/MuninnPageCache.java:983-984`).
  - DuckDB has one buffer pool that sets memory limits for every user of the pool (R-DUCK `buffer_pool.hpp:38-39`, from P-STO §Q3).
  - `memmap2::Mmap::map` is an `unsafe fn` (P-STO §Q3).
  - PostgreSQL uses the operating-system cache by default; direct I/O is the developer option `debug_io_direct`, empty by default (R-PG `doc/src/sgml/config.sgml:12891-12906`).
  - Copy buffers of fixed size: LMDB's environment copy uses `MDB_WBUF` = 1 MiB (R-LMDB `libraries/liblmdb/mdb.c:11140`); PostgreSQL's base backup uses `SINK_BUFFER_LENGTH` = max(32 KiB, page size) (R-PG `src/backend/backup/basebackup.c:62`).
  - Cleaner. PostgreSQL's background writer writes dirty buffers ahead of the clock sweep (`BgBufferSync`, R-PG @ `71e406c` `src/backend/storage/buffer/bufmgr.c:3858`), every `bgwriter_delay = 200ms` (`src/backend/utils/misc/postgresql.conf.sample:205`).
  - Ring. PostgreSQL gives a bulk read a ring of 256 kB (`BAS_BULKREAD`, `ring_size_kb = 256`, R-PG @ `71e406c` `src/backend/storage/buffer/freelist.c:444-461`), "a small ring of buffers ... reused for the whole scan" (`src/backend/storage/buffer/README:213-217`).
  - No time-to-live: correctness comes from single copies and write-through, so a timer can only serve stale data or evict useful data. Design D10 ([M-S8D](../evidence/sprint-8/03-storage-core-design.md)).
- **Crates**: none provides a buffer pool usable under `#![forbid(unsafe_code)]`. `parking_lot` is not used; whether `std` latches are fast enough is to be measured (unverified).
- **Rejected**:
  - mmap: needs `unsafe`, and the crate could not cap the operating-system cache.
  - A fixed split between cache and execution memory: FR-LIM-003 sets one cap for both.
  - A default cap derived from physical memory: FR-LIM-003 removed it, because several databases may share one process.
  - LRU lists: more bookkeeping under concurrency than a clock, and no requirement favours them.
  - 2Q, ARC or CLOCK-Pro: no evidence favours them over the clock; choosing needs measurement.
  - A scan that only leaves usage counts unchanged (Neo4j's `PF_TRANSIENT`, study only): the scan still moves the shared clock hand and lowers the usage of hot pages; the ring keeps it inside its own slots.
  - A time-to-live on any cache (Evidence).
  - WAL page images and the in-memory free-page set outside the cap (the earlier rule, user decision 2026-10-02): about 3× the cap in the worst case. The record stream ([TS-09](transactions-and-recovery.md#ts-09-wal-and-group-commit)) and the on-disk free list ([TS-05](#ts-05-files-and-pages)) remove both.
  - Direct I/O now: see I/O, above.

## TS-12 Checksums, corruption and integrity check

- **Decision**:
  - CRC-32C protects every page, every WAL frame and each `CONTROL` slot. A page checksum is verified on every read from disk.
  - **Page number binding.** A page's CRC-32C is computed over its page number, as 8 little-endian bytes, followed by bytes 4 to 8 191 of the page. A valid image of page A read at page B's position therefore fails B's checksum: a misdirected write, or a stale page from another position, is detected. Such a read fails with corruption and sets the unusable latch, like any checksum failure (below). A page record lies in WAL frames whose CRC-32C covers its page number ([TS-09](transactions-and-recovery.md#ts-09-wal-and-group-commit)).
  - **Limit.** The checksum has 32 bits and a data file can hold up to 2<sup>50</sup> − 1 pages ([TS-13](transactions-and-recovery.md#ts-13-recovery) step 6), so some pairs of page numbers give the same checksum for the same content. A misplaced page is therefore not always detected. Which pairs collide was not computed (unverified).
  - A checksum failure, or a failed write or sync other than a reservation ENOSPC ([TS-05](#ts-05-files-and-pages), [TS-09](transactions-and-recovery.md#ts-09-wal-and-group-commit)), sets a database-wide "unusable" latch while the database is open. The failing operation and every later one fail until the database is reopened.
  - At open, `CONTROL` and the WAL from the redo point are verified ([TS-13](transactions-and-recovery.md#ts-13-recovery)).
  - The on-demand integrity check reads every page below `page_count` once, except the pages a build record owns, which it assigns to that record without reading them: a running build owns pages it has not written yet (`src/storage/check.rs:511-517`). Free-listed pages are read, because they keep a valid image ([TS-05](#ts-05-files-and-pages) Build pages; `check.rs:220-226`). It checks:
    - its checksum, on the image read from the data file. A page the pool holds dirty has no on-disk image yet, so it is read from its frame and has no checksum to check (`Checker::load`, `check.rs:144-157`);
    - the B+tree invariants: key order, separators, sibling links;
    - page membership: every page below `page_count` is page 0, in exactly one tree, in the free list, or in exactly one build record ([TS-05](#ts-05-files-and-pages) Build pages), and no page at or above it is referenced (`Store::check`, `src/storage/check.rs:486-547`). The free list is read by streaming its trunk chain, one trunk at a time ([TS-05](#ts-05-files-and-pages) Free space): page 0's free-list fields equal the open database's, only the head trunk has taken entries, `max_batch` never decreases along the chain and is at most the last batch applied, the chain ends at the tail trunk, and the listed pages add up to the free page count (`check_free_list`, `src/storage/check.rs:183-241`);
    - the consistency between trees, for every graph of the latest committed catalog (`Engine::check_graphs`, `src/storage/graph.rs:834-1077`). This part holds the commit latch and reads the latest committed state with every stamp, without a snapshot: commits and garbage collection change trees only under that latch ([TS-16](transactions-and-recovery.md#ts-16-commit-protocol), [TS-14](transactions-and-recovery.md#ts-14-mvcc)), so no tree changes during the check, as for the page checks (`Store::check`, `src/storage/check.rs:488`). Commits wait for the check's whole length: a cost in liveness, not in safety. It checks that:
      - the catalog cache equals the latest committed definitions read from the catalog tree, not from the cache (`definitions`, `src/catalog/mod.rs:573-599`); each tree those definitions name (a graph's node, edge and adjacency trees, an index's tree and side tree), the catalog tree and the statistics tree is a live directory entry, not missing or dropped; and each live directory entry is one of those trees (`catalog::check`, `src/catalog/mod.rs:629-707`). Test `the_integrity_check_reconciles_the_directory_with_the_catalog` (`src/index/tests.rs:1444`). `check_graphs_except` and `check_integrity_except` exclude trees a test created outside the catalog and exist for tests only; the product `check_integrity` excludes none (`src/storage/graph.rs:989-1000, 1062-1072`);
      - each edge has exactly one OUT entry at its source and one IN entry at its target, with its type; each adjacency entry belongs to such an edge;
      - the `deleted_ts` of every edge equals that of its two adjacency entries, 0 for a live edge, because one commit deletes all three;
      - a live edge's endpoints are live nodes; a deleted edge's endpoint, if still present, was not deleted before the edge (a node delete deletes its edges or fails, and garbage collection may have removed an endpoint deleted earlier);
      - the statistics equal an exact recount ([TS-17](catalog-and-indexes.md#ts-17-catalog-and-statistics) Statistics);
      - **garbage completeness** (design D6): every entry of a stamped tree with a delete stamp, version entries included, and every dropped tree has exactly one garbage-tree entry, and every garbage-tree entry has its target ([TS-14](transactions-and-recovery.md#ts-14-mvcc) Garbage collection);
      - **version entries** (design D1): every version entry has a delete stamp, and its base key has a current entry in the same tree ([TS-06](#ts-06-graph-layout) Version entries). Garbage collection removes entries in `deleted_ts` order, and a current entry is deleted after every version it replaced, so no version outlives its current entry;
      - **degree entries** (design D7): the degree entries of every dense node equal the counts of its adjacency entries per direction and type ([TS-17](catalog-and-indexes.md#ts-17-catalog-and-statistics) Degree tree);
      - each entry of an ONLINE index matches a record with the indexed values, and each record that an ONLINE index of its graph covers has its entry there ([TS-18](catalog-and-indexes.md#ts-18-indexes-and-constraints)): one scan of the element tree probes the index for each key a record gives, and one scan of the index probes the record of each live entry (`index::check`, `src/index/mod.rs:1021-1112`). POPULATING indexes are not compared. Test `the_index_check_reports_entries_and_records_that_do_not_match` (`src/index/tests.rs:1778`).

      **Memory.** One scan of the edge tree and one of the adjacency tree per graph, and one of the element tree and one of the index per ONLINE index, with point lookups in the other trees through the buffer pool, so the check holds one entry at a time, besides the recount's one count per statistic, and reserves nothing from the accountant. The catalog reconciliation also holds one copy of the definitions, which the cache holds anyway, and one identifier per live tree. The page checks and the cross-tree checks each report at most 1 000 problems (`MAX_PROBLEMS`, `src/storage/check.rs:47`).
- **Satisfies**: FR-REC-003, FR-REC-005, FR-REC-006, FR-REC-007, FR-REC-008, FR-REC-010.
- **Evidence**:
  - CRC-32C is used by the PostgreSQL WAL (R-PG `src/include/access/xlogrecord.h:49`), InnoDB pages, and Neo4j log entries (R-NEO `community/wal/.../CommitLogEntrySerializerV4_2.java:67`). redb uses XXH3-128 (P-STO §Q6).
  - Neo4j ships a consistency checker (R-NEO `community/consistency-check`).
  - Garbage completeness, version-entry and degree-entry checks: designs D1, D6 and D7 ([M-S8D](../evidence/sprint-8/03-storage-core-design.md)). D6 and D7 state the garbage and degree invariants; the version-entry invariant follows from the D1 apply order and the D6 removal order.
  - Cross-tree checks under a lock. PostgreSQL's `bt_index_parent_check` holds a ShareLock, "assumed to prevent any kind of physical modification to the index structure", for its whole run (R-PG @ `1f22453` `contrib/amcheck/verify_nbtree.c:278-302, 348-358`). SQLite's `integrity_check` probes each index for each row (R-SQLITE @ `97048e9` `src/pragma.c:2075-2095`), and so does Turso (R-TURSO @ `8cc059b` `core/translate/integrity_check.rs:548-647`). DECISION 198 on rmp task #32.
  - Measured (TEST 200 and 208 on rmp task #32): with the latch removed, a check under concurrent edge changes and collection failed in 8 of 8 runs; mutating either endpoint rule (`src/storage/graph.rs:889, 892`) fails `the_integrity_check_reports_an_edge_whose_endpoint_was_deleted_first`; the check's peak heap on its thread was 120 009 B at 1 000 and at 4 000 edges (`the_graph_check_stays_within_the_memory_cap`, measured with `allocation-counter`, [TS-30](quality-and-testing.md#ts-30-testing-and-conformance)).
  - Page number binding. PostgreSQL mixes the block number into every page checksum "to detect the case where a page is somehow moved to a different location" (R-PG `src/include/storage/checksum_impl.h:167-169, 172, 193`). InnoDB stores the page number in the page header (`FIL_PAGE_OFFSET`, R-INNO `include/fil0types.h:44-46`) and stops when a page it reads holds another number (`buf/buf0buf.cc:5800-5821`). Turso passes the page number to its checksum functions but does not use it (R-TURSO `core/storage/checksum.rs:35, 81-83`); neither did lpg before task #23 (`src/storage/page.rs:8, 87-91`) ([P-TEST](../evidence/research/research-04-turso-libsql.md) §2, R9). The page format changes before it is frozen (user decision 2026-10-03, rmp task #23).
- **Crates**:
  - `crc32c` 0.6.8: dependency. Apache-2.0/MIT, 85.9 M downloads, no runtime dependencies, repository active in 2026-02.
  - `crc-fast`: fallback.
  - `crc32fast`: rejected, it computes CRC-32/IEEE, not CRC-32C.
  - `xxhash-rust`: rejected, its BSL-1.0 licence is not used elsewhere.
- **Rejected**:
  - Checksums verified only by repair or by a check (redb), which fails FR-REC-005.
  - No page number binding (Turso): a valid page at the wrong position passes its checksum (FR-REC-005, FR-REC-008).
  - XOR of the page number into the checksum (PostgreSQL, whose block numbers have 32 bits): lpg page numbers have 64 bits, so only 32 of them could be mixed in, and pages p and p + 2<sup>32</sup> would always share a checksum.
  - Seeding the CRC-32C with the page number: the seed of `crc32c_append` is a `u32` (`crc32c` 0.6.8 `src/lib.rs:49`), the same truncation.
  - Storing the page number in the header and comparing it on read (InnoDB): 8 more header bytes per page for what the checksum binds at no cost in space.
  - Cross-tree checks in a read-only transaction at a snapshot (the earlier rule; PostgreSQL amcheck's `heapallindexed` scan uses a snapshot, R-PG @ `1f22453` `contrib/amcheck/verify_nbtree.c:11-14, 98`): garbage collection could remove an edge and its entries during the check, and the delete-stamp comparison covered only stamps between the snapshot and the last applied commit, an empty range on an idle database (audit finding B1, FINDING 189 on rmp task #32). Pinning the garbage-collection horizon for it would add a registry path while commits still race the scans (DECISION 198).
  - Collecting every key in memory, or charging the key sets to the accountant: unbounded in the graph's size. A Bloom filter (amcheck): probabilistic (DECISION 198).

## TS-27 Single-process lock

- **Decision**:
  - Open first checks that `CONTROL` exists; if not, it fails without creating any file (FR-DB-004).
  - If `CONTROL` exists and `LOCK` is missing, open fails with the error "`LOCK` missing", distinct from corruption, and creates no file (user decision 2026-10-02). Create, restore and migration always leave `LOCK` in place ([TS-05](#ts-05-files-and-pages), [TS-26](operations.md#ts-26-backup-restore-import-and-export), [TS-28](operations.md#ts-28-format-versioning-and-migration)), so it is missing only after an external deletion, or when the location is a backup artefact ([TS-26](operations.md#ts-26-backup-restore-import-and-export)). Recreating it would let a second handle open while the first still holds the lock on the deleted file (FR-DB-006, FR-DB-007).
  - Create and open then lock `LOCK` with `File::try_lock` through `Storage::try_lock`. A second open from another process, or from the same process, gets `WouldBlock` and fails.
  - The lock is released when the last clone of the handle is closed or dropped ([TS-02](architecture.md#ts-02-async-api-and-threading)).
- **Satisfies**: FR-DB-004, FR-DB-006, FR-DB-007, FR-STO-002, FR-STO-004.
- **Evidence**:
  - `File::try_lock` was stabilised in Rust 1.89.0 (D-RUST); on Linux it uses `flock` (P-STO §Q8).
  - Measured ([M-LOCK](../evidence/locktest/main.rs)): a second descriptor in the same process gets `WouldBlock`, and another process is refused.
  - fjall locks its database the same way (R-FJALL `src/locked_file.rs`).
- **Crates**: `fs2` (last release 2018), `fs4` and `fd-lock` are not needed since Rust 1.89.
- **Rejected**:
  - `fcntl` record locks: per process, so they cannot detect a second open in the same process.
  - PID files: they need stale-lock detection.
  - Recreating a missing `LOCK` and accepting the risk (LMDB opens its lock file with `O_CREAT`, R-LMDB `libraries/liblmdb/mdb.c:5339, 5346, 5417`; `mdb_env_setup_locks`, `5957`): two handles can then hold the database at once.
  - Recreating a missing `LOCK` and rechecking it periodically (PostgreSQL creates `postmaster.pid` with `O_CREAT | O_EXCL` at start, R-PG `src/backend/utils/init/miscinit.c:1226`; once a minute it reopens the file, and a missing file or a foreign PID forces an immediate shutdown, `miscinit.c:1649-1707`, `src/backend/postmaster/postmaster.c:1794-1813`): a background task, and two handles coexist until the next recheck, which then stops the first one.
