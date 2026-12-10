# Neo4j persistence mechanics, studied for lpg Sprint 8 ("Persistence first architecture")

- **Source:** Neo4j Community, shallow clone at `/tmp/neo4j`, branch `2026.10`, tag `2026.10.1`, commit `2994b43b44f35bf6520bd2667ab181bb76a45585`. All paths below are relative to `/tmp/neo4j/community/` unless stated.
- **lpg baseline:** `/tmp/claude-1000/s/433691847921/scratchpad/lpg-current-architecture.md` (HEAD `4ca8972`), cited as "lpg-assessment §n" with the gap ids it uses (B1–B3, M1–M9, m1–m8, Q1–Q8).
- **Method:** source reading only. Nothing was built, run or measured. Enterprise-only mechanisms are described from official documentation, labelled "documentation only, source not available".
- **Licence (read first).** Neo4j Community is GPLv3 (`/tmp/neo4j/LICENSE.txt:1-2`; every file header, e.g. `io/.../muninn/MuninnPageCache.java:7-10`). lpg `CLAUDE.md` ("Copying code") forbids copying GPL-only code and counts a port to Rust of "its code, concept or solution" as a copy. **Every ADOPT/ADAPT verdict below is therefore a design direction, not permission to port.** Each one names, where it exists, a non-GPL origin of the same idea (paper or permissively licensed engine). Whether a Neo4j-only idea may be reimplemented at all is open question OQ-1.
- **Labels used:** UNVERIFIED = not confirmed in this study. "trained knowledge" = from my training, not re-checked here, and not used as the sole basis of any verdict.

---

## 1. Page cache (Muninn)

Design document in-tree: `io/src/main/java/org/neo4j/io/pagecache/impl/muninn/page-cache-internals.adoc` (cited as "PCI.adoc"). Each claim below was checked against the code.

### 1.1 Memory layout
1. **Page size.** `PageCache.PAGE_SIZE = 8192` (`io/.../pagecache/PageCache.java:51`). Files map with a *file page size* ≤ the cache page size, so record files can use a whole multiple of the record size (PCI.adoc "Overview").
2. **Page metadata (frame) array.** One off-heap block of 32 B per page (`PageMetadata.java` javadoc lines 37-58, `META_DATA_BYTES_PER_PAGE = 32`):
   - 8 B sequence-lock word (`OFFSET_LOCK_WORD = 0`);
   - 8 B pointer to the 8 KiB buffer (`OFFSET_ADDRESS = 8`);
   - 8 B last-modifying transaction id, or the previous chain version for multi-versioned pages (`OFFSET_LAST_TX_ID = 16`);
   - 8 B page binding (`OFFSET_PAGE_BINDING = 24`): 40-bit file page id, 21-bit swapper (file) id and 3-bit usage counter.
3. **Lazy buffers.** The metadata array is allocated when the cache is created. Page buffers are allocated on the first fault into each frame (`PageMetadata.ensurePageAllocated`; PCI.adoc "PageList").

### 1.2 File page → frame mapping (translation table)
- Each mapped file has a two-level array: a root `int[][]` of chunks of 2^12 = 4096 `int` entries (`MuninnPagedFile.java:93-95`). An entry holds a frame index or `UNMAPPED_TTE = -1` (`:80`).
- Lookups are lock-free volatile reads. Growth runs under `synchronized expandCapacity` and publishes a new root (`:1077-1105`; PCI.adoc "TranslationTable").
- **Chunks are allocated eagerly for the whole file length** (`expandCapacity` fills every new root slot with `newChunk()`, `:1083-1085`). The cost is 4 B of JVM heap per file page, which grows with file size, not cache size: about 512 MiB for a 1 TiB file (derived: 2^27 pages × 4 B).

### 1.3 Pin and page-fault path
`MuninnPageCursor.pin` (`MuninnPageCursor.java:332-374`):
1. Read the translation-table entry.
2. If it is mapped: `tryLockPage` (an optimistic stamp for readers, a write lock for writers), then check `isBoundTo(swapper, filePageId)`. On a match, pin; on a mismatch, unlock and loop. This handles races with eviction.
3. If it is unmapped: `uncommonPin` calls `pageFaultLatches.takeOrAwaitLatch(filePageId)` (`:384`). The `LatchMap` is a fixed array of 128 latches indexed by a hash of the page id (PCI.adoc "LatchMap"). If another thread holds the latch, wait for it and loop. Otherwise re-check the entry under the latch.
4. `pageFault` (`:407-428`):
   - `grabFreePageRef`: take a free frame, already exclusively locked;
   - `loadPage`: bind the frame and `pread` into it through the swapper;
   - publish the frame index to the translation table;
   - convert the exclusive lock to a read stamp or a write lock;
   - release the latch.
5. Each pin increments the usage counter, capped at 4 (`init`, `:194-204`; `PageMetadata.MAX_USAGE_COUNT = 4`). The increment is skipped when the cursor was opened with `PF_TRANSIENT` (`MuninnPageCursor.java:144`; `PagedFile.java:83` "Do not update page access statistics").

### 1.4 Latches: sequence lock with optimistic reads
PCI.adoc "OffHeapPageLock" and `MuninnReadPageCursor.java:71-75, 114-126`:
- **Readers never lock.** They take a stamp. After reading, `shouldRetry()` re-validates the stamp and, if any writer overlapped, resets the cursor so the caller re-reads.
- **Writers take a shared write lock.** Writers do not exclude each other; higher layers must prevent conflicting writes, through entity locks for record stores and single-writer or latch crabbing for GBPTree (PCI.adoc).
- **Flush lock.** It lowers the dirty bit only if no write overlapped the flush.
- **Exclusive lock.** Used for eviction and faulting.
- **Consequence for readers.** A reader can observe torn bytes until `shouldRetry` says retry. Out-of-bounds accesses go to a shared "victim page" so garbage lengths cannot fault (PCI.adoc "Victim Page"). This design needs raw memory access (`UnsafeUtil.loadFence`, PCI.adoc "Roach Motel").

### 1.5 Eviction: CLOCK with a background evictor and cooperative fallback
- **Free list.** It starts as an `AtomicInteger` that hands out never-used frames. Once those run out, it becomes a CAS-linked list of `FreePage` (`MuninnPageCache.grabFreeAndExclusivelyLockedPage`, `:856-906`).
- **Background evictor.** `continuouslySweepPages` (`:980-1011`) parks until the free list is short, then runs its own clock arm. The arm decrements usage counters and evicts frames that reach 0 (`evictPages`).
- **Free-frame target.** `keepFree = clamp(maxPages × 5 %, min(maxPages/2, 30), 100 000)` (`:145, :457-464`). PCI.adoc's "30 pages" is out of date; the code uses 5 %, bounded as shown.
- **Park timeout.** The evictor parks for 10 ms at a time (`EVICTOR_PARK_TIMEOUT`, `:137`).
- **Cooperative eviction.** When the free list is empty, the faulting thread starts its own clock arm at a *random* index and evicts the first frame whose usage reaches 0 (`cooperativelyEvict`, `:915-944`). It throws `CacheLiveLockException` after N full sweeps.
- **Eviction protocol** (PCI.adoc "Locking Protocol"):
  1. check the frame is loaded and its usage reaches 0;
  2. take the exclusive lock and re-check;
  3. flush the page if dirty;
  4. clear the translation-table entry through the swapper callback;
  5. unbind the frame;
  6. put it on the free list.
- **No WAL check at eviction.** A dirty record page can be written whenever it is evicted. This is safe only because recovery replays record-level redo since the last checkpoint (§5); a page never needs to wait for its log.
- **Evictor errors** are latched in `evictorException` and raised through `assertHealthy` on the next fault (PCI.adoc "Background Eviction Process").
- **Scan resistance.** None beyond `PF_TRANSIENT`. There are no ring buffers. PCI.adoc names LeanStore's cooling-stage approach as "worth considering in the future" (section "CLOCK", NOTE).

### 1.6 Dirty-page flushing
`MuninnPagedFile.doFlushAndForceInternal` (`:565-700`):
1. Walk the **entire translation table** of the file in file-page order.
2. For each mapped page: check the dirty bit under an optimistic stamp, take the flush lock, re-check the binding and the dirty bit.
3. Collect runs of dirty pages. When `MERGE_PAGES_ON_FLUSH` is set and buffers are contiguous in memory, one I/O vector covers several pages; alternatively a temporary buffer combines pages (`server.memory.pagecache.flush.buffer.enabled`, default false, 128 pages; `GraphDatabaseSettings.java:721-735`).
4. Write with vectored I/O, then `swapper.force()`, which is `channel.force(false)` (`SingleFilePageSwapper.java:548-560`).
   - The code carries a TODO: "it'd be awesome if, on Linux, we'd call sync_file_range(2)" (`:572`).
   - Mapping `force(false)` to `fdatasync(2)` is a JDK implementation detail (trained knowledge, UNVERIFIED here).

Other options:
- **`PF_EAGER_FLUSH`** flushes a page right after its write cursor unpins, with no fsync (PCI.adoc NOTE).
- **I/O limiting.** `IOController` can throttle checkpoint flushing (`IOController.java` javadoc). Community returns `IOController.DISABLED` (`kernel/.../pagecache/CommunityIOControllerService.java:29`). `db.checkpoint.iops.limit` (default 600) is "ignored in Neo4j Community Edition" (`GraphDatabaseSettings.java:595-608`).

### 1.7 Pinning, prefetch, direct I/O, async I/O
- **Pinning.** A pin lasts while a cursor sits on a page. There are no long-term pins; the root and inner pages of GBPTrees stay resident only through their usage counts.
- **Read-ahead.** `PF_READ_AHEAD` (`PagedFile.java:69`) starts a `PreFetcher` background thread that follows a scanning cursor (PCI.adoc "Prefetcher"). Up to `server.memory.pagecache.scan.prefetchers = 4` threads (`GraphDatabaseSettings.java:712-716`).
- **Direct I/O.** `server.memory.pagecache.directio` defaults to false. It works "only on Linux and only for a subset of record formats that use platform aligned page size" (`GraphDatabaseSettings.java:779-783`); the swapper adds `ExtendedOpenOption.DIRECT` (`SingleFilePageSwapper.java:108-111`).
- **Async I/O.** `server.memory.pagecache.async` defaults to false, x86 Linux only (`:785-788`).

### 1.8 Sizing and stores larger than the cache
- **Sizing.** `server.memory.pagecache.size` defaults to null. The heuristic is "50% of available RAM minus the max heap size (but not larger than 70x the max heap size)" (`GraphDatabaseSettings.java:698-708`). The official guidance is to cache "as much of the data and indexes as possible" ([Memory configuration](https://neo4j.com/docs/operations-manual/current/performance/memory-configuration/), "Page cache").
- **Larger than RAM.** CLOCK plus demand paging (PCI.adoc "CLOCK"). Record traversal is pointer chasing, so each hop can be a random miss (§2.6). No other degradation strategy exists.

### 1.9 Warmup (Enterprise, documentation only, source not available)
- The settings are declared in Community and described as "available in Neo4j Enterprise Edition" (`GraphDatabaseSettings.java:738-776`): `db.memory.pagecache.warmup.enable` (default true), profile interval 1 min, a `preload` alternative, and `order` NONE/ALPHABETIC/PRIORITY.
- No warmer class exists in the Community tree (grep for `Warmer`: no main-code hit).
- Documented behaviour: the database periodically records which store-file pages are in memory into a `profiles` directory and reloads them after a restart ([Disks, RAM and other tips](https://neo4j.com/docs/operations-manual/current/performance/disks-ram-and-other-tips/)).

### 1.10 Multi-versioned pages (hooks in Community, implementation Enterprise)
- **Mapping option.** `PageCacheOpenOptions.MULTI_VERSIONED`: "Each page has some bytes reserved for version data" (`PageCacheOpenOptions.java:54-57`). `RESERVED_BYTES = 16` (`PageCache.java:57`).
- **Write path.** `MuninnWritePageCursor.pinCursorToPage` (`:215-238`):
  1. read the page's head version (the first 8 B);
  2. if it is not the current committing transaction id, call `versionStorage.createPageSnapshot(...)`, which copies the old page image into a version store;
  3. write the snapshot's reference at `NEXT_REFERENCE_OFFSET = 8` (`VersionStorage.java:29`);
  4. stamp the head with the committing transaction id.
- **Read path.** `MuninnReadPageCursor.pinCursorToPage` (`:81-94`): if the head version is not visible to the reader's context, call `versionStorage.loadReadSnapshot`, which follows the chain.
- **What this means.** It is **page-level copy-on-write MVCC**, with a per-page version chain.
- **What Community contains.** Only `EmptyVersionStorage` (`VersionStorage.java`). Where the version store lives (RAM or disk), how it is garbage-collected, and what isolation it gives are **UNVERIFIED**: no official documentation describing it was found (search of neo4j.com, see §6).

---

## 2. Record store format

Format selection: `db.format` defaults to `aligned` in Community. `block` is the Enterprise default; `standard` and `high_limit` are deprecated (`GraphDatabaseSettings.java:189-200`; [Store formats](https://neo4j.com/docs/operations-manual/current/database-internals/store-formats/)).

### 2.1 Addressing
- Fixed-size records. `pageId = id / recordsPerPage` and `offset = (id % recordsPerPage) × recordSize` (`kernel/impl/store/RecordPageLocationCalculator.java`). `recordsPerPage = (filePageSize − reservedBytes) / recordSize` (`CommonAbstractStore.java:391`).
- **`standard`:** `filePageSize = 8192 − 8192 % recordSize`, so file pages are not 8 KiB-aligned on disk.
- **`aligned`:** `filePageSize = 8192`, with padding at the end of each page (`BaseRecordFormat.java:108-110`). Neither format lets a record span pages.
- **id = offset.** A lookup by id is one page access, with no tree descent.

### 2.2 Exact layouts (standard and aligned share them)

| Record | Size | Layout (source) |
|---|---|---|
| Node | 15 B | header byte (in-use bit, 3 high bits of the relationship pointer, 4 high bits of the property pointer); `nextRel` int; `nextProp` int; labels 5 B (int + byte); extra byte (bit 0 = dense) (`NodeRecordFormat.java:31-32, 55-79, 88-118`) |
| Relationship | 34 B | header; `firstNode` int; `secondNode` int; type int (16-bit type plus high bits of five pointers); `firstPrev`, `firstNext`, `secondPrev`, `secondNext` ints; `nextProp` int; extra byte (first-in-start-chain, first-in-end-chain, two "guaranteed dense" bits) (`RelationshipRecordFormat.java:33-35, 63-110`) |
| Property | 41 B | 1 B high bits; `prev` int; `next` int; payload 32 B = 4 blocks of 8 B (`PropertyRecordFormat.java:34-38`). Block header: 24-bit key token (`PropertyBlock.java:65`) and 4-bit type at bits 24-27 (`PropertyType.java:256-257`) |
| Relationship group | 25 B | type + in-use + high bits, `next`, `firstOut`, `firstIn`, `firstLoop`, `owningNode` (`RelationshipGroupRecordFormat.java:31-38`) |
| Dynamic (string, array, labels) | header 8 B (`DynamicRecordFormat.java:31-32`) | block 128 B → 120 B data for strings and arrays; 64 B → 56 B for labels (`GraphDatabaseSettings.java:82-85`; `RecordFormatPropertyConfigurator.configureRecordFormat`) |
| Token | 5 B + name in a dynamic store (30 B blocks) | `TokenRecordFormat.java:30`; `TokenStore.java:56` |

Id limits: nodes and relationships 2^35, properties 2^36, relationship types 2^16, property keys 2^24 (`StandardFormatSettings.java:25-37`).

### 2.3 Relationship chains
- Each relationship sits in **two doubly-linked lists**, one per endpoint (`firstPrev/firstNext`, `secondPrev/secondNext`).
- New relationships are inserted at the head (`RelationshipCreator.connectRelationship`, `:164-230`).
- **The chain degree is stored in the "prev" field of the first record in the chain**: "Degrees are stored in the backward pointer of the first in chain!" (`RelationshipCreator.java:136`).

### 2.4 Dense nodes
- A node becomes dense when its chain degree reaches `db.relationship_grouping_threshold` (default 50; `GraphDatabaseSettings.java:794-799`; `RelationshipCreator.convertNodeToDenseIfNecessary`, `:141-160`).
- A dense node's `nextRel` points to a chain of group records, one per type. Each group holds the heads of the out, in and loop chains (`connectDense`, `:300-380`).
- Above `DEFAULT_EXTERNAL_DEGREES_THRESHOLD_SWITCH = 10` relationships in one group chain, the degree moves to the GBPTree degrees store (`RelationshipModifier.java:59`; `RelationshipCreator.java:375-389`). This avoids rewriting the first-in-chain record on every insert, which would be a contention point.
- Dense-node locking (`RelationshipModifier.modifyRelationships`, `:95-121, 136-200`):
  - all locks are taken before any change, sorted by type and id;
  - a sparse node gets an exclusive NODE lock;
  - a dense node gets only a *shared* RELATIONSHIP_GROUP lock, so concurrent inserters can share it, plus exclusive locks on the neighbouring relationship records at the insertion point;
  - the lock is upgraded to exclusive only to create a group.

### 2.5 Properties and labels
- **Properties.** The node's `nextProp` points to a chain of property records with up to 4 blocks each.
  - Inline: scalars, `SHORT_STRING` and `SHORT_ARRAY` (encoded into blocks).
  - Otherwise `STRING` and `ARRAY` point to chains of 120 B dynamic records (`PropertyType.java:36-187`).
- **Labels.** A 40-bit field in the node record.
  - Inline form: the high 4 bits give the count and 36 bits are split evenly among the labels (`InlineNodeLabels.java:42, 122, 181`).
  - If the labels do not fit, the field points to a dynamic label chain (`DynamicNodeLabels`).

### 2.6 Read cost in page accesses (derived from the layouts; not measured)
Records per 8 KiB page in `aligned`: node 546, relationship 240, property 199, group 327.

- **Node by id:** 1 page (node store).
- **All properties of a node:** 1 page per property record in the chain, plus 1 page per dynamic record of long values. Records in a chain are rarely in the same page after updates, because ids are reused from the free list (§3).
- **Relationships of a sparse node:** 1 page per relationship. Each step follows `firstNext`/`secondNext` to an arbitrary id. **O(degree) random page accesses.**
- **Relationships of a dense node, one type and direction:** the group chain (1 page per group visited, sorted by type) plus O(degree of that type) relationship pages.
- **Comparison with lpg.** lpg reads one B+tree descent plus a contiguous leaf range of 33 B keys (lpg-assessment §1, §10), roughly 200+ adjacency entries per leaf. When the cache is a few percent of the store, lpg's layout needs far fewer misses per expansion.
- **Neo4j's own direction.** Its replacement format moves to locality: "block" stores "properties ... in the same blocks as their nodes and relationships" in 128 B node blocks, with large-degree nodes in "a tree sorted by type and direction" ([Store formats](https://neo4j.com/docs/operations-manual/current/database-internals/store-formats/), "Block format"; documentation only, source not available).

---

## 3. Id allocation and reuse

### 3.1 `IndexedIdGenerator` (`id-generator/.../indexed/IndexedIdGenerator.java`)
- **Free-id store.** One GBPTree per id type, used as a bitmap. Each entry covers `IDS_PER_ENTRY = 128` ids (`:91-94, :146`).
- **States.** The value `IdRange` holds three bitsets (`IdRange.java:35-37, 78-88`):
  - COMMIT (0 = used, 1 = unused);
  - REUSE (1 = free);
  - RESERVED.

  State = USED, DELETED (unused but not yet reusable) or FREE.
- **In-RAM cache.** A small cache of ready-to-use ids: 256 slots (`SMALL_CACHE_CAPACITY`, `:152`) or 8192 (`LARGE_CACHE_CAPACITY`, `:160`). `FreeIdScanner` refills it from the tree. **RAM does not grow with the number of free ids.**
- **Safe reuse after delete.**
  1. A committed delete marks the id DELETED.
  2. `BufferingIdGeneratorFactory` frees ids (marks them FREE) "at safe points in time, after all transactions which were active at the time of freeing, have been closed" (`BufferingIdGeneratorFactory.java:55-56`). A maintenance job runs every 400 ms (`internal.db.idcontroller.maintenance_interval`, `GraphDatabaseInternalSettings.java:2028-2030`).
- **The wait queue spills to disk.**
  - With `internal.dbms.id_buffering.offload_to_disk`, default **true** (`GraphDatabaseInternalSettings.java:1547-1548`), the buffered ids go to `DiskBufferedIds` (`BufferingIdGeneratorFactory.java:183-185`).
  - These are append-only 50 MiB segments, each chunk tagged with the transaction snapshot (`DiskBufferedIds.java:68, 117-137`).
  - They are **not fsynced** ("don't flush (i.e. force) it, it's just unnecessary work", `:135`) and are deleted at startup (`clearExistingSegments`, `:86`).
- **Crash safety.**
  - The id tree is made durable only at checkpoint. Recovery re-marks ids by replaying commands (`RECOVERY` mode "id tracking", `kernel-api/.../TransactionApplicationMode.java`).
  - On every open the generator bumps a *generation*. A DELETED id written in an older generation reads as FREE: "lazy normalization of id states" (`IndexedIdGenerator.java:163-166`).
  - No transaction survives a restart, so every buffered delete becomes reusable without the lost buffer.

### 3.2 GBPTree page free-list
- On disk: a linked list of free-list pages holding `(generation, pageId)` entries (`FreelistNode.java` javadoc; `FreelistIdProvider.java:73-94`).
- The reader position never passes entries of the unstable generation. A freed page is reused only after a checkpoint has made its freeing stable.
- Only a small read cache is kept in RAM (`FreelistIdProvider.java:92-97`).

### 3.3 Contrast with lpg
- lpg loads the whole free-page list into RAM at open, 8 B per free page and outside the cap (B2; `freelist.rs:153-186`).
- lpg keeps a delete GC queue in RAM with no reservation, and a full-database seed scan after a crash (B3; `gc.rs:220-249`).

Neo4j shows three patterns that address these:
- (a) persistent free space with a bounded RAM cache;
- (b) horizon-gated reuse queues spilled to non-durable disk segments;
- (c) a restart-generation trick that makes the lost queue irrelevant after a crash.

---

## 4. Write path

### 4.1 Transaction state
- **Where it lives.** Uncommitted changes live in `TxState` (`kernel/.../api/state/TxState.java`) in JVM heap. "Neo4j holds not yet committed data, the result, and intermediate states of the queries in memory" ([Memory configuration](https://neo4j.com/docs/operations-manual/current/performance/memory-configuration/), "Transaction").
- **Limits:**
  - `db.memory.transaction.max`: default 0, meaning "largest possible value" (`GraphDatabaseSettings.java:1062-1068`);
  - `db.memory.transaction.total.max`: default 0, unlimited (`:1053-1060`);
  - `dbms.memory.transaction.total.max`: default 70 % of max heap (`:1035-1051`).

  Exceeding a limit throws `MemoryLimitExceededException` (`common/.../memory/MemoryLimitExceededException.java:37`).
- **Write locks** are taken when the operation runs, for example `nodeSetProperty` → `acquireExclusiveNodeLock(node)` (`kernel/.../newapi/Operations.java:1336-1339`). They are held until commit or rollback.

### 4.2 Conversion to commands at commit
Done in the committing thread before the log append (`RecordStorageEngine.createCommands`, `:431-488`):
1. `TransactionToRecordStateVisitor` walks the TxState.
2. `TransactionRecordState` loads each affected record's **before** image and builds its **after** image. It runs relationship linking and dense-node locking (§2.4) and allocates ids.
3. `TransactionCountingStateVisitor` computes counts deltas. On a label change it reads the node's **degrees per type and direction** to adjust relationship counts (`TransactionCountingStateVisitor.java:126-144`), not the full relationship list.
4. `extractCommands` emits token, node, relationship, property and group commands, each **sorted by id** (`TransactionRecordState.java:161-230`, e.g. `:205`), plus counts commands (`RecordStorageEngine.java:480-482`).
5. Lock verification (`CommandLockVerification`).

### 4.3 Log format
- **Physiological at record granularity.** Each command is `(type, id, before record, after record)` (`Command.BaseCommand(before, after)`, `Command.java:163`; `LogCommandSerializationV5_0.writeNodeCommand`, `:631-636`, writes the id, then the before node record, then the after node record).
- **Idempotent.** An after image is an absolute overwrite of a fixed-offset record.
- **Checksummed.** Log entries carry a CRC32C chained with the previous transaction's checksum (`io/.../fs/ChecksumWriter.java:24`; `BatchingTransactionAppender` `previousChecksum`).
- **Rotation and retention.** Logs rotate at `db.tx_log.rotation.size = 256 MiB` (`GraphDatabaseSettings.java:663-667`). Retention defaults to `"2 days 2G"` (`:649-662`), so logs are kept beyond the last checkpoint for backup.

### 4.4 Commit process
`InternalTransactionCommitProcess.commit` (`:62-91`):
1. `appendToLog`.
2. `applyToStore`.
3. `close`, which makes the transaction visible as closed.

**Append (`BatchingTransactionAppender.register`, `:61-96`):**
- Under `synchronized (logFile)` (`:67`), the batch is serialised into the log buffer. `db.tx_log.buffer.size` is 512 KiB to 4 MiB depending on the CPU count (`GraphDatabaseSettings.java:668-682`).
- **Group commit** happens in `TransactionLogFile.forceAfterAppend` (`:811-848`), a leader/follower scheme. Each committer pushes a `ThreadLink`. The thread that wins `forceLock.tryLock()` forces the log for everyone queued (`forceLog`, `:1177-1187`). The others park for up to 100 ms and wake when marked done.
- **Force failure → database panic**, and all later commits fail (`:1181-1183`, `assertNoPanic`). This is fsyncgate-correct behaviour.
- A dedicated appender thread (`QueueTransactionAppender`) is used when `internal.dbms.tx.logs.dedicated.appender` is set (default false, `GraphDatabaseInternalSettings.java:1518-1520`) or for multi-versioned stores (`TransactionAppenderFactory.java:47-58`).

**Apply (`RecordStorageEngine.apply`, `:511+`):**
- `LockGuardedNeoStoreTransactionApplier` writes after images into store pages while holding exclusive `LockService` entity locks (`:294`; `LockGuardedNeoStoreTransactionApplier.visitNodeCommand`).
  - `LockService` is a second lock layer that "should be removed" (`lock/.../LockService.java:27`).
  - Query readers do not take it: its SHARED users are only store scans for index population and recovery (grep `LockType.SHARED`).
- Index updates and id-generator updates go through `IndexUpdatesWorkSync` and `IdGeneratorUpdatesWorkSync` (`RecordStorageEngine.java:168, 177`), a flat-combining batcher: concurrent committers hand their updates to whichever thread holds the work.
- Counts and degrees deltas are applied as CAS into an in-memory change map (§8).
- **No global apply latch.** Store apply runs in parallel across committers. Only the log append is serialised.

### 4.5 A transaction larger than memory
- **Community:** the whole TxState is in heap, so a transaction larger than memory fails with `MemoryLimitExceededException` or the JVM runs out of memory. `ChunkedTransactionSink.EMPTY` is used unless the store is multi-versioned (`KernelTransactionImplementation.java:1915-1926`).
- **Multi-versioned stores** (Enterprise-only format): `ChunkSink` writes chunks of `internal.db.multiversion.transaction.chunk.size = 10 MiB` (`GraphDatabaseInternalSettings.java:1646-1648`) to the log before the final commit. Rollback applies before images (`TransactionApplicationMode.MVCC_ROLLBACK`; `TransactionRollbackProcess`).
- This is a STEAL-like path: uncommitted data reaches the log and the store, and before images undo it. Its end-to-end correctness is **UNVERIFIED** (Enterprise store not available).

---

## 5. Checkpoint and recovery

### 5.1 Triggers
`db.checkpoint` policy, default PERIODIC (`GraphDatabaseSettings.java:530-557`):
- `db.checkpoint.interval.tx = 100000` (`:567`);
- `db.checkpoint.interval.time = 15min` (`:579-580`);
- `db.checkpoint.interval.volume = 250MiB` for the VOLUME policy (`:590-593`);
- VOLUMETRIC (keep up with log retention) and CONTINUOUS (Enterprise) also exist.

Thresholds are polled every 10 s (`CheckPointThreshold.java:40`).

### 5.2 Checkpoint sequence
`CheckPointerImpl.doCheckpoint`, `:271-353`:
1. Pick the last *closed* (applied) batch and its log position (`checkpointByTrigger`, `:213-231`).
2. `forceOperation.flushAndForce`: flush and fsync every paged file, covering record stores, GBPTree indexes, the counts store, the degrees store and the id generators, which checkpoint their trees and bump their generations (`:300-311`). The flush runs **concurrently with new commits**, so this is a fuzzy checkpoint.
3. Append a checkpoint entry to the separate checkpoint file, pointing at the chosen log position (`:318-329`).
4. Prune logs older than that position, as retention allows (`:341-343`).

I/O throttling is disabled in Community (§1.6).

### 5.3 Recovery
`kernel/.../recovery/TransactionLogsRecovery.java`:
1. **Find the start.** The last valid checkpoint gives the oldest not-visible log position (`performRecovery`, `:168-210`).
2. **Reverse recovery** (`:243-252, 582-598, 655-690`). Read the log backwards from the end to the checkpoint and apply the **before** images to the record stores only (`REVERSE_RECOVERY`: "only apply to neo store", `kernel-api/.../TransactionApplicationMode.java:62-72`).
   - Stated purpose: "Rewinding the store back to the point of the last checkpoint will allow for correct updates to indexes, because indexes reads from a mix of log and store to produce its updates" (`:64-67`).
   - Pages flushed after the checkpoint, by eviction or by the fuzzy checkpoint, may hold changes that are newer than the checkpoint.
3. **Forward recovery** re-applies **after** images with indexes and counts (`RECOVERY` mode: "extra care should be taken to ensure idempotency", `:51-58`).
4. **Incomplete transactions** are rolled back or the log is truncated (`:180-189`).

Idempotency of each structure:
- **Record stores:** absolute fixed-offset images.
- **GBPTrees:** writes after the last checkpoint live in unstable copy-on-write pages. After a crash those pointers are treated as CRASH generation, and `CrashGenerationCleaner` "Scans the entire tree and checks all GSPPs, replacing all CRASH gen GSPs with zeros" (`gbptree/CrashGenerationCleaner.java:43`). It runs as a cleanup job over page ids `[low, high)` (`:96-140`; scheduled at `MultiRootGBPTree.java:1446-1455`). Replay must include at least every write since the checkpoint (`MultiRootGBPTree.java` javadoc, lines ~120-140).
- **Counts:** a transaction id is skipped if it is ≤ `highestGapFreeTxId` or in the persisted `strayTxIds` set (`counts/TxIdInformation.java:41-43`).

### 5.4 Torn pages
- **No page checksums** in record stores or the page cache. A grep for checksum/CRC in `record-storage-engine/src/main` and `io/.../pagecache` hits only migration, import and consistency-checker files.
- **GBPTree** has checksums only on generation-safe pointers ("A GSP consists of [generation,pointer,checksum]", `GenerationSafePointer.java:34`) and on its duplicated tree-state header ("state acting as checksum", `TreeState.java:117`).
- **Implied tolerance** (my analysis, not stated in Neo4j docs): a torn record page is repaired only if every torn record was changed after the last checkpoint, because redo rewrites it, and the device leaves each sector either old or new. A sector containing garbage, or a bit flip in a record that was not re-logged, is **not detected** at read time.
- **Detection** is left to the offline consistency checker (`record-storage-engine/.../consistency/checker/`; `neo4j-admin database check`).

### 5.5 Log pruning
- Prune only below the last checkpoint's oldest not-completed position (`CheckPointerImpl.java:342`), subject to `db.tx_log.rotation.retention_policy` (`GraphDatabaseSettings.java:649-662`).
- Log files are preallocated (`db.tx_log.preallocate = true`, `:686-688`).

---

## 6. Concurrency and isolation

- **Isolation: read committed.**
  - Official: the read-committed level is marked "Default", and "A transaction that reads a node/relationship does not block another transaction from writing" ([Concurrent data access](https://neo4j.com/docs/operations-manual/current/database-internals/concurrent-data-access/)).
  - Source: "Neo4j currently has Read Committed transactions and statements … in Neo4j statements are also Read Committed" (PCI.adoc "Version Context").
  - Lost updates are possible unless Cypher or the user takes write locks (same docs page).
- **Readers take no locks.** They read the current store pages with optimistic page stamps (§1.4) plus their own TxState. The GBPTree doc says readers "can see parts of transactions that are not fully applied yet" (`MultiRootGBPTree.java:116-118`).
- **Writers** take exclusive entity locks at operation time (§4.1), with ordered acquisition on relationship changes (§2.4). Default locks on create and delete are a node lock, and for relationships a lock on the relationship and both nodes (docs page above).
- **Lock manager.** `ForsetiLockManager` (Community): shared and exclusive locks with CAS fast paths (`ForsetiLockManager.java:41-50`).
  - Deadlock detection uses **dreadlocks** wait-list union (`:44-68`), with a verification graph walk to drop false positives (`:69-86`).
  - Lock acquisition has no timeout by default (`db.lock.acquisition.timeout = 0`, docs page above).
  - Non-GPL origin: Koskinen & Herlihy, "Dreadlocks: Efficient Deadlock Detection", SPAA 2008 (trained knowledge).
- **Snapshot statement execution.** An opt-in "snapshot query execution" keeps the last modifying tx id per page and **restarts the query** if it saw a newer page (PCI.adoc "Version Context"; `PageMetadata` `OFFSET_LAST_TX_ID`). It is optimistic page-version validation, not MVCC.
- **MVCC in Community: none.** Multi-version page hooks exist but only `EmptyVersionStorage` ships (§1.10).
  - Enterprise multi-version store: no official page describing it was found. The concurrent-data-access page "does not mention snapshot isolation, MVCC, or multi-version concurrency". Mechanics beyond the Community hooks, and the isolation level, are **UNVERIFIED**.
- **Compared with lpg.** lpg requires serializable by default plus snapshot isolation, and "reads never block and are never blocked by writes". Neo4j Community meets the second requirement only by giving up consistency (read committed, partial visibility). It offers nothing for serializable MVCC.

---

## 7. Indexes

### 7.1 GBPTree mechanics (`index/src/main/java/org/neo4j/index/internal/gbptree/`)
- **What it is.** "A generation-aware B+tree … directly atop a PageCache with no caching in between", with left and right sibling links (`MultiRootGBPTree.java:89-91`).
- **Generations.** A checkpoint increments the generation (`:93-95`).
  - Nodes that survived a checkpoint (*stable*) are immutable. Changing one copies it into the unstable generation first (`:97-101`).
  - Every child or sibling pointer is a **pair** (stable, unstable) with generation and checksum (`:103-107`; GSP, `GenerationSafePointer.java:34`).
- **Crash safety without a WAL.**
  - Writes after the last checkpoint are unsafe until the next one (`:121-137`).
  - After a crash, CRASH-generation pointers are zeroed (§5.3) and the owner replays its updates from the transaction log.
  - The tree itself is never logged.
- **Concurrency.**
  - The original model is a single writer with lock-free readers (`:109-111`).
  - Parallel writers now coordinate by "Better Latch Crabbing", optimistic first, then pessimistic (`LatchCrabbingCoordination.java:31-45`).
  - `W_BATCHED_SINGLE_THREADED` is a faster exclusive writer for sorted inserts (`DataTree.java:32, 50-55`).
- **Seek cursors.**
  - Keys move only left → right between nodes, so forward seeks never miss keys (`SeekCursor.java:58-63`).
  - Backward seeks scout the sibling with a linked cursor (`:118-121`).
  - Isolation is read committed (`MultiRootGBPTree.java:116`).
- **Free pages.** A free-list with generations (§3.2).

### 7.2 Token lookup indexes
- Layout: key `(tokenId int, idRange long)`, value a **64-bit bitmap** of entity ids in that range (`TokenScanKey.java:27-28`; `TokenScanValue.java:26`).
- **Created by default** for nodes and relationships when a database is created (`Database.postStartupInit` → `createTokenIndexes`, `kernel/.../database/Database.java:797-829`). A warning is logged if they are missing (`:801-808`).

### 7.3 RANGE, POINT and TEXT indexes
- **RANGE:** GBPTree with typed composite keys (`RangeKey`, `RangeLayout`, `RangeIndexProvider`).
- **POINT:** GBPTree keyed by a space-filling-curve value (`PointIndexReader.java:30-50` uses `SpaceFillingCurve`).
- **TEXT:** Lucene (`lucene-index/.../text/TextIndexProvider.java:55`).

### 7.4 Index updates on commit
- `IndexTransactionApplierFactory` derives updates from the commands' before and after images plus store reads ("indexes reads from a mix of log and store", `TransactionApplicationMode.java:64-67`).
- They are applied through `IndexUpdatesWorkSync` after the store apply, with no global latch (§4.4).

### 7.5 Index population for large data
- `BlockBasedIndexPopulator` "stores scan updates in parallel append-only files. When all scan updates have been collected each file is sorted and then all of them merged" (`BlockBasedIndexPopulator.java:81-83`).
- Memory per job is bounded at about `blockSize × workers × mergeFactor` (`:93-104`; about 80 MiB with 1 MiB buffers and 8 workers, `:89-91`).
- Updates that arrive during population are buffered and applied afterwards ("a global buffer for external updates", `:87-88`).

---

## 8. Counts store and statistics

- **`GBPTreeGenericCountsStore`** (`storage-engine-util/.../counts/GBPTreeGenericCountsStore.java:86-99`):
  - updates are **deltas**, CAS-applied to an in-memory `CountsChanges` map;
  - the map is written to the GBPTree only at checkpoint, with a short critical section that swaps in a fresh map;
  - reads combine the tree with the change map.
- **Idempotent replay.** Applied transaction ids are tracked (`TxIdInformation.java:41-43`), so replaying counts commands from the log after a crash is exact and needs no recount.
- **Keys.** `nodeKey(labelId)` and `relationshipKey(startLabel, type, endLabel)` (`GBPTreeCountsStore.java:70, 88`). At most one label of a relationship key is specific: `updateRelationshipCount` increments `(ANY,type,ANY)`, `(label,type,ANY)` and `(ANY,type,label)`, `TransactionCountingStateVisitor.java:156-160`. RAM is schema-sized.
- **Label change.** Relationship counts are adjusted from **degrees per type and direction** (`TransactionCountingStateVisitor.java:126-144`). For a dense node the degrees come from group records and the degrees store, so the cost is O(groups). For a sparse node the walk covers a chain of fewer than 50 records.
- **`GBPTreeRelationshipGroupDegreesStore`.** Same delta design, keyed by `(groupId, direction)`, for groups above 10 relationships (§2.4).
- **Planner inputs:**
  - exact counts from the counts store;
  - index selectivity from **background index sampling**, triggered when updates exceed `db.index_sampling.update_percentage = 5` % of the index (`GraphDatabaseSettings.java:626-642`), with a sample size limit of 8 MiB.

  No exact distinct-key statistic is maintained on the commit path.

---

## 9. Schema, catalog and tokens

- **Tokens.**
  - `TokenRegistry` holds name → id and id → token maps behind a volatile `Registries` reference, with copy-on-write insertion (`token-api/.../TokenRegistry.java:39-44, 174-192`).
  - All tokens are loaded at start and never evicted.
  - New tokens are created in their own isolated transaction: "Creates a key within its own transaction … If there is a running a transaction … it will be temporarily suspended" (`IsolatedTransactionTokenCreator.java:35-38`).
- **Schema cache.**
  - `SchemaCache` (`storage-engine-util/.../schema/SchemaCache.java`) is fully resident and updated when schema commands are applied (`BridgingCacheAccess`).
  - A schema change clears the kernel "schema state" (`TransactionToRecordStateVisitor.java:79`; `BridgingCacheAccess.java:47`), which in turn drops the query plan cache (§10).
- **Schema store.** A record store (`SchemaRecordFormat`) whose rules are stored as property chains (`SchemaStore`).

---

## 10. Caches and their invalidation

| Cache | Bound / eviction | Invalidation | Evidence |
|---|---|---|---|
| Page cache | Fixed size (`server.memory.pagecache.size`); CLOCK with usage counter 0..4; background evictor plus cooperative eviction | None needed (single copy of each page). Dirty pages written at eviction or checkpoint | §1; `PageMetadata.java` (`MAX_USAGE_COUNT = 4`), `MuninnPageCache.java:457-464, 915-944` |
| OS page cache | Kernel | Kernel; bypassed only with `directio` (default off) | `GraphDatabaseSettings.java:779-783` |
| Query plan cache | Caffeine `maximumSize`, 1000 entries per database (`server.memory.query_cache.per_db_cache_num_entries`). Caffeine's size-based policy is W-TinyLFU ([Caffeine wiki, Efficiency](https://github.com/ben-manes/caffeine/wiki/Efficiency), trained knowledge) | (a) **whole cache cleared on any schema change** (schema-state creator calls `queryCache.clear()`); (b) a plan is **stale when statistics diverge** by more than `dbms.cypher.statistics_divergence_threshold = 0.75`, decaying to 10 % after about 7 h; checked at most every `dbms.cypher.min_replan_interval = 10s` and only if `lastCommittedTxId` changed; (c) a change in procedure signature. **No TTL** | `cypher-cache/.../CaffeineCacheFactory.scala:77-79`; `GraphDatabaseSettings.java:360-391`; `SchemaHelper.scala:41-47`; `DefaultPlanStalenessCaller.scala:62-96`; `QueryCache.scala:137-146` |
| Schema cache | All resident | Write-through when schema commands are applied | §9 |
| Token registry | All resident, append-only | Copy-on-write insert | §9 |
| Id cache | 256 or 8192 ids per id type | Refilled from the id tree by `FreeIdScanner` | §3.1 |
| Counts / degrees change maps | Distinct changed keys since the last checkpoint (schema-sized) | Written back at checkpoint | §8 |
| GBPTree root-mapping cache (multi-root trees) | LFU (`SharedMultiRootLfuCache.java`) | — (internals not studied: UNVERIFIED) | file exists in `gbptree/` |
| Warmup profile (Enterprise) | Resident-page snapshot every 1 min | Rewritten periodically | §1.9 |

**TTL:** no storage-path cache uses one. The only TTL found among the settings studied is `dbms.routing_ttl`, a cluster routing table (`GraphDatabaseSettings.java:1031`).

---

## 11. Memory governance

- **Trackers.** A hierarchy of `MemoryTracker` and `MemoryPool`: global, per database, per transaction (`common/.../memory/`).
  - `LocalMemoryTracker` reserves from its parent pool in grabs of at least 1 KiB (`DEFAULT_GRAB_SIZE = 1024`, `LocalMemoryTracker.java:42`; javadoc `:30-36`).
  - Heap and native memory are tracked separately (`MemoryTracker.allocateHeap/allocateNative`).
- **Page cache** memory is off-heap and fixed. Its metadata is allocated up front (§1.1).
- **Spill vs fail.**
  - Community has **no disk spill** for Cypher Sort, Aggregation, Distinct or other eager operators.
  - Evidence: a case-insensitive grep for `spill` in `cypher/`, `common/` and `kernel/src/main` finds only a plan-printing class and `OverspillingMemoryPool`, which overflows into a shared *memory* pool (`OverspillingMemoryPool.java:3-6`). A grep for external-sort or temp-file use in `cypher/*/src/main` finds only test utilities.
  - Exceeding a limit raises `MemoryLimitExceededException` and fails the query or transaction.
- **Where disk is used for large intermediate data:**
  - index population (§7.5);
  - deleted-id buffers (§3.1);
  - the offline importer (not studied).

---

## 12. Read/write trade-offs of the record design

1. **Strength: no index lookup to find adjacent records.** A relationship id is an offset, so one hop is one record read, with no B+tree descent (§2.1, §2.3). This pays off when the working set is cached.
2. **Weakness: no locality.** Adjacency is a linked list across the relationship store, so a node's relationships are scattered. When the cache holds only part of the store, an expansion costs up to O(degree) random misses (§2.6). Property chains behave the same way.
   - Neo4j's Enterprise default (`block`) moves to co-location and type/direction-sorted trees for dense nodes (§2.6). This is the strongest evidence against the record layout for disk-first use.
3. **Update costs:**
   - *Insert:* head insertion touches the new relationship, both endpoint node records and the old first relationship of each endpoint chain (2-4 records), and updates the degree in the first record of the chain (§2.3).
   - *Delete:* unlinks neighbours on both chains (`RelationshipDeleter`).
   - *Dense node:* conversion at 50, and degree contention avoided by moving degrees to the degrees store above 10 (§2.4).
4. **Write amplification:**
   - The log carries before and after images of every touched record (§4.3), small but double-imaged.
   - Each dirty page is rewritten in full at checkpoint or eviction.
   - Indexes and counts are not logged physically; they are re-derived (§5.3).
5. **Concurrency costs:**
   - Writer-writer conflicts are serialised by entity locks, with possible deadlocks (detected by Forseti).
   - Readers never block, but see read-committed, partially applied state (§6).
6. **Known weaknesses:**
   - no page checksums (§5.4);
   - translation table sized to the file, not the cache (§1.2);
   - every checkpoint walks the whole translation table of every file (§1.6);
   - a crash triggers full-tree cleanup scans of every GBPTree (§5.3);
   - no MVCC in Community (§6);
   - no spill to disk (§11).

---

## 13. Verdict table

Verdicts are design directions under the GPL restriction (see the header and OQ-1).

| # | Mechanism | Neo4j behaviour | lpg today | Verdict | Reason | Evidence |
|---|---|---|---|---|---|---|
| 1 | Page size 8 KiB, 32 B frame metadata, lazy buffers | §1.1 | 8 KiB pages; frame table `cap/8192`; buffers allocated when the accountant grants them | **KEEP** | Same design | `PageCache.java:51`; `PageMetadata.java:37-58`; lpg `pool.rs:5-7, 192-219` |
| 2 | Translation table: dense per-file 2-level `int` arrays, eager | 4 B/file page, outside the cache budget; checkpoint walks it all | 128-shard `RwLock<HashMap>`, sized by the cache | **KEEP** lpg; **REJECT** the dense table | lpg RAM must not grow with data size (lpg-assessment severity rule). A dense table costs about 512 MiB per TiB. Lock-free lookup alone does not justify it | `MuninnPagedFile.java:93-95, 1077-1105, 565-620` |
| 3 | Optimistic seqlock page reads + victim page | Readers read possibly torn bytes, then `shouldRetry` | Shared/exclusive page latches | **REJECT** | In Rust, a racy read of non-atomic bytes is undefined behaviour; avoiding it needs `unsafe` (forbidden) or atomic-word page buffers. lpg's "readers never blocked" is a transaction-level property guaranteed by MVCC; page latches are short | PCI.adoc "OffHeapPageLock", "Victim Page"; `MuninnReadPageCursor.java:71-75, 114-126` |
| 4 | Fault coordination with a latch map (128 latches, hashed) | Single faulter per page | Fault under the shard write latch | **KEEP** (equivalent); ADAPT only if profiling shows shard contention | Equivalent effect; no measured need | PCI.adoc "LatchMap"; lpg `pool.rs:356-397` |
| 5 | CLOCK, usage cap 4 | §1.5 | Clock sweep, cap 5 (PostgreSQL) | **KEEP** | Same family; the cap difference has no evidence either way | `PageMetadata.java` (`MAX_USAGE_COUNT = 4`); lpg `pool.rs:14-21` |
| 6 | Background evictor keeping a free-frame reserve (5 %, clamp [30, 100 000]) + cooperative fallback | Faulting threads rarely evict; dirty pages written by the evictor | Synchronous evict and write in the faulting thread; no background writer (m1) | **ADAPT** | Add a background cleaner/evictor that keeps N clean free frames and writes dirty frames whose LSN is durable. Keep the lpg WAL-before-data check (Neo4j has none). Keep synchronous eviction as fallback. Same idea as PostgreSQL's bgwriter (PostgreSQL licence) | `MuninnPageCache.java:145, 457-464, 915-1011`; lpg `pool.rs:654-705` |
| 7 | `PF_TRANSIENT`: scans do not bump usage | Used for consistency check and index scans | Scans enter pages with usage 1 (m2) | **ADAPT** | Cheap scan resistance: full scans, integrity check and recount should not raise usage. Ring buffers are the stronger PostgreSQL option (see §14) | `PagedFile.java:83`; `MuninnPageCursor.java:144`; lpg `pool.rs:381` |
| 8 | Read-ahead thread (`PF_READ_AHEAD`) | Sequential file scans | None | **REJECT** for now | lpg leaves are not file-sequential, so file-order prefetch has little value; prefetching right siblings is a separate, unmeasured idea | PCI.adoc "Prefetcher" |
| 9 | Flush in file order with vectored/merged writes | §1.6 | Checkpoint writes dirty durable frames | **ADAPT** | Sort a checkpoint's dirty pages by page number and coalesce runs into positioned vectored writes. The safe-Rust API choice (e.g. `rustix::io::pwritev`) needs a crate decision | `MuninnPagedFile.java:565-700` |
| 10 | Checkpoint I/O limiter | Disabled in Community; Enterprise default 600 IOPS | None | **REJECT** for now | Advisory; Neo4j itself ships it disabled in Community; no lpg requirement | `CommunityIOControllerService.java:29`; `GraphDatabaseSettings.java:595-608` |
| 11 | Direct I/O option | Off by default; aligned formats only | Buffered; OS double-caching outside the cap (m3) | **ADAPT** (optional, measured) | Would remove double caching and bring RSS inside the cap. Feasible in safe Rust (`O_DIRECT` through `custom_flags`; aligned buffers via `#[repr(align(4096))]` blocks). Must be measured on persistent storage, never on `/tmp` | `GraphDatabaseSettings.java:779-783`; `SingleFilePageSwapper.java:108-111` |
| 12 | Async I/O (x86 only) | Off by default | — | **REJECT** | Platform-limited, off by default | `GraphDatabaseSettings.java:785-788` |
| 13 | Page cache sizing heuristic | 50 % RAM − heap | Cap is a required argument | **KEEP** lpg | Explicit cap is lpg's requirement (FR-LIM-003) | `GraphDatabaseSettings.java:698-708` |
| 14 | Warmup by resident-page profile (Enterprise) | Snapshot every 1 min; reload on restart | None | **ADAPT** (optional) | Cheap: persist the resident page numbers at checkpoint, prefetch them in the background after open. Shortens time to steady state at 1–10 % cache. Documentation only, no source | §1.9; docs link |
| 15 | Multi-versioned pages (page-level copy-on-write version chains) | Hooks only in Community | Old versions RAM-only (M1) | **Candidate, needs study** (not decidable from Neo4j) | The only Neo4j artefact touching M1; Enterprise implementation unavailable and undocumented | `MuninnWritePageCursor.java:215-238`; `MuninnReadPageCursor.java:81-94`; `VersionStorage.java` |
| 16 | Fixed-size records, id = offset | §2.1 | B+tree keyed by id, records inline with properties | **REJECT** | Gains one descent (inner pages are cached), but forces separate property and label stores with chains (§2.6). lpg inline records read one leaf | §2.1-2.6 |
| 17 | Linked-list adjacency ("index-free adjacency") | O(degree) random pages per expansion | Clustered adjacency B+tree (33 B keys) | **KEEP** lpg | lpg's layout is better for disk-first; Neo4j's own `block` format moved to locality | §2.6; Store formats docs |
| 18 | Dense-node degree summaries (degree in first-in-chain; external degrees store above 10; dense at 50) | Degree per (node, type, direction) without scanning | Label change scans the node's whole adjacency under the commit latch (TS-17; M6) | **ADAPT** | Keep a per-(node, dir, type) degree counter, at least for high-degree nodes (thresholds to be measured), so statistics deltas on label change are O(types), not O(degree) | `RelationshipCreator.java:136, 300-389`; `RelationshipModifier.java:59`; `TransactionCountingStateVisitor.java:126-144` |
| 19 | Dense-node lock protocol (shared group lock, ordered acquisition) | §2.4 | Lock table; MVCC with SSI | **REJECT** (mechanism); **ADOPT** the principle "acquire multiple locks in sorted order" if lpg ever waits on locks | Lock-based record linking is specific to the linked-list layout; lpg adjacency inserts are independent keys | `RelationshipModifier.java:95-200` |
| 20 | Inline labels in the record | 36 bits inline, else dynamic | Labels inline in the record | **KEEP** | Same | `InlineNodeLabels.java:42` |
| 21 | Id/free-space store with bounded RAM cache (GBPTree bitmap, 128 ids/entry; cache of 256/8192) | RAM independent of free-id count | Whole free-page list in RAM, outside the cap (B2) | **ADAPT** | Keep the free-page set on disk (lpg already has a trunk chain or could use a bitmap); hold only a bounded, charged cache of free page numbers, refilled lazily | `IndexedIdGenerator.java:91-94, 146-160`; `FreelistIdProvider.java:73-97`; lpg `freelist.rs:153-186` |
| 22 | Horizon-gated reuse queue spilled to non-durable disk segments (50 MiB, no fsync, cleared at start) | Deleted ids wait on disk for the visibility horizon | GC queue in RAM, uncharged (B3) | **ADAPT** | Spill the GC queue to append-only temp segments tagged with the horizon; only a bounded window stays in RAM | `BufferingIdGeneratorFactory.java:55-56, 160-185`; `DiskBufferedIds.java:68-137` |
| 23 | Restart generation makes the lost queue irrelevant after a crash | Persisted DELETED state + generation → FREE | Full-database GC seed scan after an unclean open (M8) | **ADAPT** | lpg needs a persisted, logged "garbage index" (e.g. a tree keyed by delete timestamp and tree/key, written in the commit batch). After a crash every entry is collectable (no surviving snapshots), so it is a range scan, not a full scan. Neo4j proves the principle; the structure is lpg's own | `IndexedIdGenerator.java:163-166`; lpg `gc.rs:220-249` |
| 24 | TxState in heap, per-tx / global memory limits | §4.1 | Write set charged to the cap | **KEEP** | Equivalent bound; lpg's cap is stricter | `GraphDatabaseSettings.java:1035-1068` |
| 25 | Record-level physiological commands (before + after) in a logical log | Small log; idempotent fixed-offset overwrite | Full 8 KiB page image per changed page per group (M9) | **ADAPT** | The lesson is log volume: lpg should log page-local operations, not full images. B+tree entries move, so idempotency needs page-LSN-guarded physiological redo (ARIES) plus full-page images only on the first change after a checkpoint for torn-page protection. Neo4j's fixed-offset trick does not transfer | `Command.java:163`; `LogCommandSerializationV5_0.java:631-655`; lpg TS-09 |
| 26 | Group commit, leader/follower | One forcer per batch | One writer thread per database, `sync_data` | **KEEP** | lpg already batches | `TransactionLogFile.java:811-848, 1177-1200` |
| 27 | Panic on log-force failure | All later commits fail | Not stated in the assessment | **ADOPT** (verify lpg) | fsyncgate: never retry after an fsync error. If lpg already does this, KEEP (OQ-3) | `TransactionLogFile.java:1179-1183` |
| 28 | Only log append serialised; command creation and derived reads before it; parallel apply with flat combining | §4.2-4.4 | All validation, index derivation, stats reads and apply under one global commit latch (M6) | **ADAPT** | Move derivation and statistics reads out of the latch: compute them in the committing thread from its snapshot, and keep only validation, sequencing and log hand-off inside. lpg's serializable validation must stay ordered, so this needs a design proof | `RecordStorageEngine.java:431-488, 511+`; `IndexUpdatesWorkSync` |
| 29 | Chunked large transactions (multi-versioned store only) | Chunks logged before commit; rollback via before images | NO-STEAL; one tx ≤ cap (M3) | **Not decidable from Neo4j** | Enterprise-only, undocumented; see §14 (InnoDB, PostgreSQL) | `KernelTransactionImplementation.java:1915-1926`; `GraphDatabaseInternalSettings.java:1646-1648` |
| 30 | Checkpoint triggers incl. log volume (250 MiB) | §5.1 | 15 min / 100 000 commits; no WAL-size trigger | **ADOPT** a volume trigger | Bounds both WAL disk use and recovery time; lpg's full-page WAL grows fast (M9) | `GraphDatabaseSettings.java:555-593` |
| 31 | Fuzzy checkpoint concurrent with commits | §5.2 | Fuzzy; redo point = durable LSN | **KEEP** | Same class | `CheckPointerImpl.java:271-353` |
| 32 | Reverse recovery with before images | Needed because pages flush freely and indexes are derived | NO-STEAL, redo-only, WAL-before-data | **REJECT** | Not needed while lpg logs derived pages and enforces WAL-before-data | `TransactionLogsRecovery.java:243-252, 655-690`; `TransactionApplicationMode.java:62-72` |
| 33 | No page checksums; torn-page tolerance through redo | §5.4 | CRC-32C per page, checked on every read; full-page WAL images | **KEEP** lpg | lpg detects corruption Neo4j cannot | §5.4 |
| 34 | Offline consistency checker | `neo4j-admin database check` | `check_integrity` (but copies whole trees, B1) | **KEEP** (fix B1 separately) | — | `record-storage-engine/.../consistency/checker/` |
| 35 | Read-committed isolation, lock-based writers, lock-free inconsistent readers | §6 | Serializable MVCC + snapshot isolation | **REJECT** | Incompatible with lpg's isolation requirement | Concurrent data access docs; PCI.adoc; `MultiRootGBPTree.java:116-118` |
| 36 | Forseti dreadlocks deadlock detection | §6 | Unknown whether lpg writers ever wait | **Conditional ADAPT** | Only relevant if lpg writers block on locks (OQ-4); otherwise REJECT. Non-GPL origin: the SPAA 2008 paper | `ForsetiLockManager.java:41-86` |
| 37 | GBPTree: generation copy-on-write, no WAL, replay from a logical log | §7.1 | Logged B-link B+trees | **REJECT** (now) | Requires a logical log to replay index updates; lpg's log is physical. Reconsider only if lpg moves to logical logging; it would also need a full-tree crash cleanup scan (§5.3), which conflicts with M8 | `MultiRootGBPTree.java:89-137`; `CrashGenerationCleaner.java:43` |
| 38 | Forward-only key movement for lock-free seeks | §7.1 | B-link (Lehman–Yao) right links | **KEEP** | Same principle (non-GPL origin: Lehman & Yao 1981) | `SeekCursor.java:58-63` |
| 39 | Default token lookup indexes created with the database | §7.2 | No default lookup index; label scans read all records (M7) | **ADOPT** | Removes full node-tree scans for label-filtered matches | `Database.java:797-829` |
| 40 | Token index value = 64-bit bitmap per (token, id range) | ~8× smaller than one entry per element | Stamped entry per (token, element) | **REJECT** (now) | lpg stamps each index entry with MVCC timestamps; a shared bitmap has no per-bit stamps. Revisit only together with the M1 versioning decision | `TokenScanValue.java:26` |
| 41 | RANGE / POINT indexes on B+trees; POINT via space-filling curve | §7.3 | B+tree; Hilbert key | **KEEP** | Same | `PointIndexReader.java:30-50` |
| 42 | TEXT via Lucene | §7.3 | — | **REJECT** | JVM dependency | `TextIndexProvider.java:55` |
| 43 | Index population: per-worker external sort + merge, bounded buffers | §7.5 | External sort + bottom-up build + side tree | **KEEP** | Equivalent | `BlockBasedIndexPopulator.java:81-104` |
| 44 | Counts: delta map + checkpoint write + applied-txid set; counts commands logged | Exact counts with no recount after a crash | Stats saved at checkpoint; **exact full recount after a crash before open returns** (M8) | **ADOPT** | Log a compact statistics delta per commit and persist the last applied commit with the statistics; recovery replays deltas from the redo point instead of recounting | `GBPTreeGenericCountsStore.java:86-99`; `TxIdInformation.java:41-43`; `RecordStorageEngine.java:482` |
| 45 | Planner selectivity by background index sampling (trigger 5 % updates) | No exact distinct-key maintenance on commit | Exact distinct-key statistic via prefix scans under the commit latch (lpg-assessment §5) | **ADAPT** | Replace exact distinct-key maintenance with sampled statistics refreshed in the background past an update threshold; removes reads from the commit path (M6) | `GraphDatabaseSettings.java:626-642` |
| 46 | Tokens: all resident, copy-on-write, created in an isolated transaction | §9 | All resident, append-only | **KEEP**; check lpg's token-creation transaction scope (OQ-5) | — | `TokenRegistry.java:39-44`; `IsolatedTransactionTokenCreator.java:35-38` |
| 47 | Schema cache write-through on commit | §9 | Same | **KEEP** | — | `BridgingCacheAccess.java:47` |
| 48 | Plan cache: size-bounded, cleared on schema change, staleness by statistics divergence with decay; no TTL | §10 | No plan cache | **ADAPT** (only if a requirement is set) | If lpg adds a plan cache: a bounded entry count charged to the cap, a catalog-version stamp for invalidation, divergence-based replanning. Not required by Sprint 8 storage goals | `SchemaHelper.scala:41-47`; `DefaultPlanStalenessCaller.scala:62-96`; `GraphDatabaseSettings.java:360-391` |
| 49 | No TTL anywhere on the storage path | §10 | No TTL | **KEEP** (REJECT TTL) | Correctness comes from single copies and write-through; TTL would add staleness with no benefit | §10 |
| 50 | Memory trackers with grab-batching (1 KiB) | §11 | Accountant charging the cap | **KEEP** | Equivalent | `LocalMemoryTracker.java:30-42` |
| 51 | No spill for Sort/Aggregate (fail on limit) | §11 | Same; fails with 51N72 (M2) | **Not decidable from Neo4j** | Neo4j has the same gap; see §14 | grep evidence §11 |

---

## 14. Decisions Neo4j cannot inform, and the references to study

| Decision (lpg gap) | Why Neo4j cannot inform it | References to study (with reason) |
|---|---|---|
| **Disk-resident MVCC versions** (M1; FR-LIM-005 conflict, lpg Q1) | Community has no MVCC. The Enterprise multi-version page store ships only hooks and no documentation (§1.10, §6) | **PostgreSQL** heap + VACUUM (versions in place on heap pages, visibility map, free space map; PostgreSQL licence). **InnoDB** undo logs + purge (rollback segments as the version store; GPL, so study only). **WiredTiger** history store (old versions spilled from cache to a B-tree; GPL/commercial, so study only). **Turso core/mvcc** at `/tmp/turso` (mandatory reference per project memory; MIT). **LeanStore** (out-of-place version chains with "commit-ordered" GC: Freitag et al., VLDB 2023, trained knowledge, UNVERIFIED citation). **Memgraph** only as a negative reference (RAM-only delta chains) |
| **Uncommitted writes larger than RAM / STEAL** (M3; lpg Q2) | Community keeps TxState in heap. Enterprise chunking is undocumented (§4.5) | **InnoDB** (STEAL with undo + redo, ARIES-style). **PostgreSQL** (writes tuples in place with xmin; abort = commit-log status, no undo). **ARIES** paper (Mohan et al. 1992) for STEAL/undo/CLR rules |
| **SSI read/write-set state larger than RAM** (M4) | Neo4j has no SSI | **PostgreSQL** `predicate.c` (summarisation of old committed serializable transactions into an SLRU; trained knowledge, UNVERIFIED file detail). Cahill et al. SSI (SIGMOD 2008); Ports & Grittner (VLDB 2012) |
| **Query operator spill** (M2) | Neo4j Community has none (§11) | **DuckDB** (out-of-core sort, hash aggregate and join; MIT). **PostgreSQL** `tuplesort.c`, hash-agg spill. **Apache DataFusion** spill (Apache-2.0, Rust) |
| **Algorithm projection larger than RAM** (M5; FR-ALG-004) | GDS is outside this repository; its projections are in memory (UNVERIFIED) | **Kùzu** (disk-based CSR adjacency; MIT). **GraphChi** (parallel sliding windows; Apache-2.0) |
| **Replacement policy beyond CLOCK** (lpg Q8) | Neo4j uses plain CLOCK and itself names LeanStore as future work (§1.5) | **PostgreSQL** buffer-access-strategy ring buffers (`src/backend/storage/buffer/README`). **LeanStore** cooling stage + pointer swizzling (Leis et al., ICDE 2018). CLOCK-Pro (Jiang et al., USENIX ATC 2005); 2Q. Measurement per lpg CLAUDE.md |
| **Physiological WAL for B+trees** (M9) | Neo4j's redo works only because records sit at fixed offsets (§4.3) | **PostgreSQL** WAL (`full_page_writes`, `XLogInsert`, nbtree redo). **InnoDB** redo log + doublewrite (study only). **SQLite** WAL as a page-image contrast (public domain) |
| **Torn-page protection without full-page WAL** | Neo4j has none (§5.4) | **InnoDB** doublewrite buffer; **PostgreSQL** `full_page_writes` |
| **Free-space map design** (B2) | Neo4j's id trees fit fixed records, not page-granular B+tree space | **PostgreSQL** FSM (`freespace.c`); InnoDB extent descriptors (study only) |

---

## 15. Open questions

1. **OQ-1 (licence, blocking for every ADOPT/ADAPT).** lpg `CLAUDE.md` counts a port of a GPL project's "code, concept or solution" as a copy and forbids copying GPL-only code. Neo4j Community is GPLv3. Should a mechanism first seen in Neo4j be implemented only when an independent non-GPL origin exists (a paper or a permissive engine)? Options:
   - (a) yes, and cite that origin; **recommended**;
   - (b) reimplementing concepts is allowed and only code copying is forbidden;
   - (c) treat Neo4j as forbidden for design input.

   Under (a), rows 6, 7, 9, 21-23, 25, 28, 30, 39, 44 and 45 already have non-GPL precedents (PostgreSQL bgwriter, ring buffers and FSM; ARIES; flat combining; default label indexes; logged deltas). This study did not check that per item.
2. **OQ-2.** The page-level multi-versioned store (§1.10) is the only Neo4j input to M1. Is it acceptable to evaluate it from the Community hooks alone, given that the Enterprise implementation and documentation are unavailable?
3. **OQ-3.** Does lpg already latch a WAL fsync failure into a permanent error state (row 27)? The assessment does not say.
4. **OQ-4.** Do lpg writers ever wait on locks, or do they abort on conflict? This decides whether deadlock detection (row 36) is needed.
5. **OQ-5.** Are lpg tokens created inside the user transaction, so that a rollback discards them, or in an isolated transaction as Neo4j does (row 46)?
6. **OQ-6.** Rows 11 (direct I/O) and 14 (warmup) are optional. They need measurement on persistent storage before any decision. `/tmp` (tmpfs) cannot show their effect.
7. **OQ-7.** No Neo4j figure was measured in this study. Every cost in §2.6 and §12 is derived from layouts.
