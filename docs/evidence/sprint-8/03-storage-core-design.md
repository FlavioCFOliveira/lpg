# lpg Sprint 8 "Persistence first architecture": storage-core design (D1–D13)

- **Scope.** Read-only design study for the crate at `/data/dev/xumiga/lpg`, branch `feature/8-persistence-first-architecture`, HEAD `4ca897245f222889dd23ee1a165457b9861d2aa5`. Nothing in the repository was changed, built or run. Nothing was written to `rmp`.
- **Inputs.** Current-state assessment `lpg-current-architecture.md` (gap ids B1–B3, M1–M9, m1–m8; cited as "A§n"); Neo4j study `neo4j-mechanics-study.md` (cited as "N§n", verdict rows "N-row k"); the lpg specs (`docs/technical-spec/*.md`, cited "TS-nn"; `docs/functional-spec/*.md`, cited "FR-…").
- **User decisions (binding, 2026-12-10)** are cited as UD1–UD6 in the order of the brief: UD1 licence rule; UD2 FR-LIM-005 revoked, old versions on disk; UD3 FR-STO-001 write bound revoked, private per-transaction spill, redo-only kept; UD4 spill files in a subfolder through the storage abstraction, cleared at open; UD5 new format version without migration; UD6 validation = correctness tests plus a measured RAM-bound check.
- **Method.** Source reading of the reference repositories below and of lpg. Decisions follow the pattern that recurs across references (CLAUDE.md "Research and decision-making"). No experiment was run; no timing is claimed.
- **Labels.** UNVERIFIED = not confirmed against a primary source in this study. "Trained knowledge" = from training only, never the sole basis of a decision.

## Reference clones (shallow, `--depth 1`)

| Path | Project | Commit | Licence | Size |
|---|---|---|---|---|
| `/tmp/turso` | tursodatabase/turso | `1ce696804a293c13cc1f62e55bfb312a375f1a09` | MIT (`/tmp/turso/LICENSE.md:1-3`) | 131 MiB |
| `/tmp/postgres` | postgres/postgres | `71e406cf4cabbd166d2d9b5273da8e43f37a8f1a` | PostgreSQL licence | 196 MiB |
| `/tmp/redb` | cberner/redb | `2007711c1711f29b847ba5668f388744f536a948` | Apache-2.0 / MIT | 3.8 MiB |
| `/tmp/leveldb` | google/leveldb | HEAD of 2026-12-10 | BSD-3-Clause | 1.7 MiB |

Total added: about 333 MiB in `/tmp` (tmpfs, 15 GiB free before cloning). Nothing was created in `/tmp/lpgram`. Nothing else in `/tmp` was touched. `/tmp/neo4j` (GPLv3) was already present from the earlier study and was read only through that study's report.

GPL projects (Neo4j, InnoDB, MySQL, WiredTiger) are study-only (UD1). Every mechanism adopted below names its non-GPL origin.

---

## 0. Shared patterns (they recur across every decision)

1. **One durable home: logged, checksummed B+trees through the buffer pool.** Every structure that today lives in RAM and grows with data (old versions, GC queues, free-page set, statistics recount input) moves into a stamped or unstamped B+tree of the data file, so it is cached by the clock sweep, logged by the WAL, verified by the page CRC-32C and recovered by redo. No new durable file type is introduced. Recurring in: PostgreSQL (versions, FSM, VM are relation forks paged through shared buffers, `src/backend/storage/freespace/README:6-11`), redb (the pending-free tree, `/tmp/redb/docs/design.md:15`), LMDB (free-page tree; TS-05 evidence `mdb.c:2640-2656`).
2. **Visibility by stamps, everywhere.** lpg already decides visibility of adjacency, index and catalog entries by `created_ts`/`deleted_ts` (TS-06 Stamps table). The design extends this rule to the old versions of records, so one visibility function serves every tree: an entry is visible to snapshot `s` iff `created ≤ s < deleted` (`deleted = 0` meaning ∞). Same rule as PostgreSQL's `xmin`/`xmax` test (`src/backend/access/heap/heapam_visibility.c:939`, `HeapTupleSatisfiesMVCC`).
3. **Work is found through an ordered on-disk index, never by a scan.** GC work, statistics replay and large-commit re-apply are located by key ranges (garbage tree by `deleted_ts`; WAL from the redo point), so crash-open cost does not grow with database size (M8).
4. **RAM is a quota with a disk fallback, or it is proven independent of data size.** Each remaining RAM structure is charged to the memory accountant and has either a spill/summary path or a proof (D13).
5. **Read outside the commit latch, decide inside it.** Disk reads move before the latch when the data read is stable (locked) or can be validated cheaply against the committed write-key sets; only page changes stay serial (D8).

---

## D1. Disk version store for old MVCC versions (M1)

### Decision
**Old versions of an entry live in the same B+tree as the entry, as adjacent "version entries"**, keyed `base_key ‖ BE64(!replaced_ts)` (bitwise complement, so the newest version sorts first), right after the current entry. The in-memory `Versions` store (`src/tx/versions.rs`) is deleted. Version entries are delete-stamped at the replacing commit, so the GC of D6 removes them with no new mechanism.

### Design
- **Entry kinds** (format 2, UD5). The leaf entry tag gains bit 3 = *version entry*; the value length becomes `tag >> 4` (today `tag >> 3`, TS-06 Stamp encoding; `src/storage/btree/node.rs:20-33`).
  - *Current entry*: key `base_key`, the newest committed value, stamps `(created, deleted)` as today.
  - *Version entry*: key `base_key ‖ BE64(u64::MAX − r)`, where `r` is the `commit_ts` of the commit that replaced it; value = the replaced value, byte for byte, or the replaced value's overflow reference (below); stamps `(created_old, deleted = r)`.
- **Which writes create a version entry.** Exactly those that today call `Versions::push` (`src/tx/commit.rs:490-517`): a stamped put over an existing entry (record updates in node/edge trees; re-puts of index and catalog keys over a delete-stamped entry). Deletes of elements only set `deleted_ts` on the current entry and create no version entry (the value is unchanged). Creations create none (the "absent" before-image is the absence of an older visible entry, as today).
- **Key-space requirement.** Version entries must sort immediately after their base key and before every other base key. This holds iff the base keys of each stamped tree are **prefix-free**. Proof: if `k' > base` and `base` is not a prefix of `k'`, they differ at some `i < len(base)` with `k'[i] > base[i]`, so `k' > base ‖ x` for every `x`.
  - Node and edge trees (8 B ids), adjacency (33 B): fixed width, prefix-free.
  - Index trees: prefix-free, because every value encoding is self-delimiting and the key ends with the 8-byte element (`src/types/key.rs:5-7`; `src/index/mod.rs:12-20`).
  - **Catalog name keys are not prefix-free** (`name_key` appends the raw name, `src/catalog/mod.rs:204-209`: "ab" is a prefix of "abc"). Format 2 encodes the name with the string escape of `src/types/key.rs` (0x00 → 0x00 0xFF, terminated by 0x00 0x00). Reverse, token and schema keys are fixed-width.
  - **Key size.** Stamped base keys are limited to `MAX_KEY − 8` = 1 016 bytes, so a version key fits the 1 024-byte limit (TS-05 Key size). `MAX_NAME` and the derived-key check (`catalog-and-indexes.md:95`) change accordingly.
- **Overflow values.** A version entry takes ownership of the replaced value's overflow chain (the reference moves, nothing is copied); the new current value gets a new chain, as today (`src/storage/btree/write.rs:822-850`). GC frees the chain with the version entry. TS-05 Reuse's premise "no old version refers to a page" becomes "an old version's pages are freed only by GC at a horizon past every snapshot that can read them"; the page-reuse registry still protects in-flight tree reads.
- **Snapshot read** (`Transaction::read_committed`, `src/tx/mod.rs:507`; scans `:579-660`). For base key `k` and snapshot `s`: seek `k`, then read entries in key order while their key has base `k`; return the first entry visible to `s` (pattern 2); none visible → absent. The current entry is read first, the version entries follow newest first. RAM: one leaf copy (bounded by the page size) plus one value, charged to the statement (D9). In the common case the versions are in the same leaf as the current entry, so a snapshot read of an updated record costs no extra page access (same locality argument as PostgreSQL HOT chains on one heap page, `src/backend/access/heap/README.HOT:6-7, 56-57`).
- **Scans** group entries by base key and emit at most one visible entry per base key. Raw store scans with no snapshot (index build's element scan, integrity check, recount) skip entries with tag bit 3.
- **Apply order invariant (committer, under the latch).** For an update of `k` by commit `c`: (1) read the current entry; (2) insert the version entry `k ‖ !c` with the old value and stamps `(created_old, c)`; (3) overwrite the current entry with the new value and `created = c`. A concurrent snapshot reader `s < c` therefore always finds a visible version: before step 3 the current entry is still visible (same value as the version entry; first visible wins), after step 3 the version entry exists. This replaces today's rule "the committer fills the old-version store before it changes any page" (TS-06, "Concurrent readers").
- **Undo of a failed small-path batch** (TS-16 step 6): unchanged; both entries are page changes restored from the page copies. `Versions::undo` disappears (fixes m6).
- **Write-write rule** (TS-15) still reads the current entry's `version_ts`: unchanged.
- **Indexes.** Index derivation reads the current entry (latest committed): unchanged. Index re-puts get version entries like records, so a snapshot index scan sees the delete-stamped old entry through the same rule.
- **Crash.** Version entries are ordinary logged page content. After recovery no snapshot survives, so every version entry is garbage; D6's garbage tree finds them by range, not by scan.
- **Memory.** No old-version bytes in RAM. The FR-LIM-005 reservations (`version_bytes`, `src/tx/versions.rs:33-35`; TS-14 "Private write sets" before-image reservation) are removed.

### References
- PostgreSQL keeps every version in the heap pages, tests visibility with `xmin`/`xmax` (`heapam_visibility.c:939`), places update chains on the same page when possible (`README.HOT:6-7, 56-57`) and prunes them on access (`pruneheap.c:272`, `heap_page_prune_opt`). PostgreSQL licence. **Adopted:** versions on disk in the data pages, stamp visibility, same-page locality.
- Turso MVCC keeps versions in memory only: `MvStore.rows: SkipMap<RowID, RowVersions>` (`/tmp/turso/core/mvcc/database/mod.rs:4735`), chains of `RowVersion { begin, end, data }` (`mod.rs:754-768`; `version_chain.rs:5-18`), collected by low-water mark (`mod.rs:8858-8897`). MIT. **Negative reference** for M1 (RAM-bound by design).
- Memgraph (BSL) and the current lpg store: newest-to-oldest chains in RAM (TS-14 evidence). Negative reference.
- InnoDB undo logs + purge, and WiredTiger history store (a separate B-tree of old versions keyed by table, key and timestamps): study-only (GPL), trained knowledge, **UNVERIFIED** here; used only as rejected alternatives.

### Rejected
- **Separate history B+tree** (WiredTiger-style, keyed `(tree, key, ts)`): every old-version read is a second descent in another tree, usually a random miss at 1–10 % cache; a second tree to log. Same-tree siblings read the same leaf.
- **Undo log / rollback segments** (InnoDB-style): a snapshot read walks undo records at random positions; needs an undo-log file format, purge and its own space management; nothing in lpg needs undo (UD3: redo-only).
- **Non-durable version file** (a temp file of versions with its own index, cleared at open): versions need no durability, but the file needs an on-disk index to stay RAM-bounded (a second B+tree implementation outside the pool and WAL), and every old-version read is random I/O. Same-tree versions are durable "for free" at the cost of WAL bytes (D4 keeps that small).
- **Version chain inside the current entry's value**: every update rewrites the whole chain; entries grow without bound under a long reader.
- **Making every version immutable with key `id ‖ !created` (no fixed current key)**: live records would carry 16-byte keys forever and point lookups would always scan; the fixed current key keeps today's 8-byte record keys.

---

## D2. Private transaction spill (M3) and the large-commit path

### Decision
1. **Write-set spill.** A transaction's write set stays an ordered in-memory map up to a quota **Q = min(64 MiB, cap / 8)** (provisional, to be fixed by measurement, like the pool minimum in TS-08). Above Q, the in-memory map is written as a sorted **run** to a private spill file (D12) and cleared. Runs are compacted when more than 8 exist.
2. **Lock escalation.** When a transaction first spills, it upgrades its `graph` lock to X for every graph its write set touches and drops its finer locks on those graphs, so the lock table stays bounded.
3. **Two commit paths.** A transaction that never spilled and whose batch is small commits on today's **small path** (TS-16, apply before durability, under the latch). A spilled or large transaction commits on a new **large path**: under the commit latch, it writes its whole batch to the WAL as **logical redo records**, makes the commit durable, and only then applies the batch to pages, so no uncommitted change ever reaches a shared page and recovery stays redo-only (UD3).

### Design
- **Run file** (format in D12): records `(tree u64, key, op)` in `(tree, key)` order, with `op` = put(value, stamp flag) | delete(stamp flag), exactly the fields of today's write-set entry; a trailing offset array (8 B per record) and a footer. RAM per run: footer + file handle + one read buffer while a cursor is open (charged).
- **Reads-own-writes.**
  - *Point read*: in-memory map, then runs from newest to oldest; per run, check `[first, last]` from the footer, then binary-search the on-disk offset array (⌈log₂ n⌉ positioned reads). Newest wins.
  - *Scans*: a k-way merge cursor of the committed cursor (D9), the in-memory range and each run positioned by binary search. Newest wins per key. RAM: one buffer per run (charged); 8 runs at most after compaction.
  - *Index scans*: today each chunk collects every own write of the element tree (m5, `src/index/mod.rs:1246-1270`). New: once per index scan, stream the transaction's own record writes of the element tree, derive the index keys they now give, and feed the matching keys to a `Sorter` (spills through D12); merge that sorted stream with the committed index range; exclude committed index entries whose element the transaction changed by a point lookup in the write set.
- **Lock escalation.** On the first spill, request `graph X` on each touched graph (TS-15 lock table, resource "graph"; the existing upgrade rule applies, so it waits for the graph's other writers, and deadlock detection covers the wait). Once granted, release the transaction's node-content, edge, node-existence and unique-value locks on that graph: graph X excludes every other writer of the graph (every writer holds graph S, TS-15 table). The write-write rule is still checked per written record at write time against the record's `version_ts`. Reads never lock, so readers are unaffected (FR-TX-006). Origin: lock escalation in Gray & Reuter, *Transaction Processing* (trained knowledge, **UNVERIFIED** page).
- **Large-path selection.** At commit: large path iff the write set spilled, or the batch (write set plus derived index writes) has more entries than one eighth of the pool's frames. Safety net: if a small-path apply is refused a frame (`MemoryLimit` during TS-16 step 6), the step is undone as today and the commit is retried on the large path.
- **Large path** (replaces TS-16 steps 5–9 for these commits):
  - L1. Outside the latch: reserve file space for a bound computed from the batch bytes (TS-05 estimate formula applied to the spilled bytes; the derivation of a true upper bound is a proof obligation of task T11).
  - L2. Take the commit latch; draw `commit_ts = c`; validate the read set (serializable, TS-15).
  - L3. **Derive pass** under the latch: stream the merged write set in key order; for each written record read its latest committed version (stable under the latch); compute index and side-tree changes, unique and other constraint checks, statistics and degree deltas (D7); push derived writes to a `Sorter`. A violation or a refused reservation aborts the transaction here, before anything is logged.
  - L4. Wait until the open group is durable (no other committer can join: the latch is held). Stream the merge of write set and derived writes as logical records `L_PUT(tree, key, value, stamps)`, `L_DEL(tree, key, deleted_ts)` into WAL frames (D4, bounded buffer), then a COMMIT record flagged *large*, carrying the first logical LSN, `c`, the counters and the statistics delta. Sync. **The transaction is committed** (FR-REC-001 commit point).
  - L5. **Apply** the same stream to pages in key order, with version entries (D1), garbage entries (D6) and degree entries (D7). Page changes are logged as physiological or full-page records (D4) in internal-batch groups that the committer closes every 1 MiB of records, so the pages it dirtied become evictable as soon as each group is durable (WAL-before-data, TS-08). No page copies are kept: there is no undo after the commit point.
  - L6. Log `L_DONE(c)`; register the write-key set (as a D3 summary when over quota); publish `c`; release the latch; release locks; delete the spill files.
  - **Failures.** Before L4's sync: abort as today, nothing applied. After it: an ENOSPC or I/O failure sets the unusable latch (TS-12); the reopen re-applies (below). The L1 reservation is designed to make ENOSPC unreachable; a refused frame cannot persist because every dirtied page becomes evictable at the next internal group.
  - **Cost, stated plainly.** Other committers wait for the whole large commit (latch held from L2 to L6); readers are never blocked. WAL holds the batch twice (logical records, then page records) until the next checkpoint, and no checkpoint runs during a large commit (the checkpoint needs the latch, D4).
- **Idempotent re-apply (recovery).** Recovery (D4) records each large COMMIT seen and each `L_DONE`. For each large commit without `L_DONE`, it streams its logical records from the WAL and re-applies each one only if its effect is absent, decided by stamps, never by page LSN:
  - `L_PUT` of a mutable record: applied iff the current entry has `created == c`; else insert the version entry `k ‖ !c` unless present, then overwrite the current entry;
  - `L_PUT` of a new or immutable entry: applied iff the key exists with `created == c`;
  - `L_DEL`: applied iff the entry has `deleted == c`;
  - garbage entries (D6): applied iff key `(c, tree, key)` exists;
  - degree entries (D7): each holds the last `commit_ts` applied, so a delta is applied iff that value is below `c`;
  - statistics: replayed by `commit_ts` (D7).
  Recovery's redo point is at or before the first logical record, because no checkpoint can run while the latch is held.
- **Abort.** Delete the spill files (D12). **Crash.** Spill files are removed at the next open (UD4); the transaction never committed.

### References
- PostgreSQL logical decoding spills a transaction's changes to per-transaction files when memory exceeds `logical_decoding_work_mem` (`src/backend/replication/logical/reorderbuffer.c:4034-4068`, `ReorderBufferSerializeTXN` `:4135`; default 64 MB, `src/backend/utils/misc/postgresql.conf.sample:151`; file name `xid-%u-lsn-%X-%X.spill`, `reorderbuffer.c:5068`), and removes them at startup (`StartupReorderBuffer`, `:5079-5099`). PostgreSQL licence. **Adopted:** per-transaction spill files over a 64 MB default quota, cleared at start.
- Turso MVCC writes committed operations to a logical log first and applies them to the B-tree later, at checkpoint, under "a blocking lock on the database so that no other transactions can run" (`/tmp/turso/core/mvcc/persistent_storage/logical_log.rs:5-10`; `core/mvcc/database/checkpoint.rs:281-291`), and truncates the log only after the database file is synced (`checkpoint.rs:210-216`). MIT. **Adopted:** durable logical records first, apply after, with writers excluded during the apply.
- LSM runs with k-way merge: lpg's own `Sorter` (`src/storage/sort.rs:1-37`) after PostgreSQL `tuplesort.c` and SQLite `vdbesort.c` (cited there).

### Rejected
- **STEAL with undo** (ARIES/InnoDB) or **STEAL with commit-status visibility** (PostgreSQL CLOG): uncommitted data would reach shared pages, forbidden by UD3.
- **Spilling dirty pages of an unfinished commit to the WAL** (Turso/SQLite pager spill, `/tmp/turso/core/storage/pager.rs:1014, 1088-1094`): pages would be read back from the WAL, and other readers share lpg pages in place; also rejected in TS-16.
- **Private copy-on-write shadow pages switched in at commit** (LMDB-style): conflicts with concurrent B-link writers on shared trees.
- **Making the spill file durable and referencing it from the commit record** (avoids the second write): UD4 clears spill files at open.
- **Apply-after-durability for every commit**: an apply failure after the commit point cannot be undone, and concurrent post-durable applies would need per-page ordering across commits; the small path keeps its undo for ordinary commits.
- **Charging the lock table and failing over the cap** (today): bounds a transaction by RAM, contrary to UD3.

---

## D3. SSI state bounded by RAM (M4)

### Decision
lpg validates backward (read intervals of the committing transaction against the write-key sets of commits in `(snapshot, commit_ts)`, TS-15). Committed transactions' **read** sets are never retained, so only **committed write-key sets** need a bound. They stay exact up to a quota **Qw = cap / 32** (provisional); above it, the oldest sets are **folded into per-tree summaries** that can only add false conflicts, never miss one. No disk spill.

### Design
- `CommittedWrites` (today `VecDeque` in `src/tx/conflict.rs:188-219`): entries `(commit_ts, keys)` charged to the accountant.
- **Summary** per tree: at most K = 8 records `(lo, hi_inclusive, min_ts, max_ts)`. Folding the oldest exact entry adds each of its keys to the newest summary of its tree (widening `lo`/`hi`, extending the ts range); when a tree has K summaries, the two oldest merge.
- **Validation** of a transaction with snapshot `s` committing at `c`: exact entries as today; plus every summary with `max_ts > s` whose interval overlaps a read interval of the same tree is a conflict (conservative).
- **Retention.** An exact entry or a summary is dropped when its `max_ts` is at or below the retention horizon = min(oldest active serializable snapshot, oldest pre-latch read point of D8).
- **Large commits** (D2) register their write keys directly as summaries when they exceed Qw.
- **Bound.** Qw + K × (number of trees) × (2 × 1 024 B + 16 B): the second term is schema-sized.
- **Correctness.** A summary interval contains every key it folded and its ts range contains every folded commit, so any true conflict with a folded key overlaps the summary with `max_ts ≥ that commit's ts > s`. FR-TX-008 already allows serialisation failures ("MAY fail"); TS-15 already accepts false conflicts from read-set merging.

### References
- PostgreSQL SSI summarises the oldest committed serializable transactions into `OldCommittedSxact` when its structures are full (`src/backend/storage/lmgr/predicate.c:320-323`, `SummarizeOldestCommittedSxact` `:1384-1391`), explicitly to "degrade performance (mostly as false positive serialization failure) gracefully in the face of memory pressure" (`predicate.c:326-330`). PostgreSQL licence. **Adopted:** lossy-conservative summarisation under memory pressure.
- lpg's own read-set merging (TS-15 "Merging").
- Cahill et al. (SIGMOD 2008) and Ports & Grittner (VLDB 2012): background only, not relied on, **UNVERIFIED** here.

### Rejected
- **Spilling write-key sets to disk** (exact): validation of a long transaction would read them back at commit; more code for false-conflict avoidance that FR-TX-008 does not require.
- **Aborting the oldest serializable transaction** to free memory: no requirement allows it; FR-LIM-005's prohibition was the user's earlier stance.

---

## D4. WAL record format (M9), torn-page protection, checkpoint triggers

### Decision
1. Keep the fixed-size frames (32 B header + 8 KiB), segments, LSN arithmetic, salt and group validity of TS-09. **A frame's payload becomes a byte stream of variable-length records**; records may span frames. A group starts on a frame boundary and its last frame (kind COMMIT) carries the commit record; the rest of that frame is zero padding.
2. **Physiological redo with page-LSN guard**: a page record names one page and an operation; redo applies it iff `page_lsn < record_end_lsn`. A **full-page image (FPI)** replaces the operation record on the first change of a page after the current redo point (PostgreSQL `full_page_writes`). This is the torn-page protection; no doublewrite file.
3. **Redo point R = the WAL insert position, fixed under the commit latch** at checkpoint step 1, published as the FPI horizon; the checkpoint then waits until R is durable before writing pages.
4. **Volume trigger**: a checkpoint also starts when the WAL written since R reaches 250 MiB.
5. **Two-pass recovery through the buffer pool**: pass 1 finds the end of the valid log; pass 2 replays records up to it through the pool.

### Design
- **Record header**: `len u32`, `kind u8`; page records add `page u64`. Integrity comes from the frame CRC-32C (every byte of a record lies in CRC-checked frames of a valid group).
- **Record kinds** (initial set; anything else is an FPI):
  - `FPI(page, 8 192 B)`: the page **after** the change (PostgreSQL logs the modified buffer; redo restores it unconditionally, `src/backend/access/transam/xlogutils.c:425-436`, `BLK_RESTORED`).
  - `LEAF_PUT(page, key, value | overflow ref, stamps, flags, freeze_h)`, `LEAF_DEL(page, key, freeze_h)`, `LEAF_STAMP(page, key, deleted_ts, freeze_h)`: one entry change in one leaf that did not split.
  - `HDR_SET(field, value)`: a field of page 0 (`page_count`, free-list head/tail, next tree id; D5).
  - Splits, root changes, inner pages, overflow pages, free-list trunks, tree frees: FPIs (new pages are full images anyway).
  - `STATS_DELTA(commit_ts, deltas)` (D7); `L_PUT`, `L_DEL`, `L_DONE` (D2); `COMMIT` (group commit record).
  - **Determinism.** Redo of a leaf record re-runs the same leaf routine on the before-image. Every input of that routine must be in the record, including the freeze horizon that drops frozen stamps on rewrite (`set_freeze_horizon`, `src/tx/commit.rs:529-531`). Invariant, tested: `redo(before, record) == after`, byte for byte.
- **Page LSN** = end LSN of the last record that changed the page (TS-09 already defines it as "the LSN that follows" the frame; same meaning, record granularity). WAL-before-data unchanged.
- **FPI rule** (under the commit latch, at record creation): emit an FPI instead of the operation record iff `page_lsn ≤ fpw_horizon`. `fpw_horizon` = R of the latest checkpoint, or the backup start point while a backup runs (TS-26: backup starts with a checkpoint, so its R is the horizon).
- **Checkpoint** (TS-11 changes):
  1. Under the commit latch: R := WAL insert position (end of the open group); `fpw_horizon := R`; build the statistics batch (D7) so its records lie at R; release the latch.
  2. Wait until the durable LSN ≥ end of the statistics batch.
  3. Write every slot dirty at step 1 (all have page LSN ≤ the durable LSN, so none is skipped), then later dirty slots whose page LSN is durable.
  4. `sync_data`, write CONTROL with R, recycle segments (unchanged).
  - **Why this change is required.** With FPIs only after R, a page whose first change after R was logged without an FPI must not be torn on disk. That holds iff every record at LSN ≥ R compared its page LSN against R; fixing R as the insert position under the latch guarantees it. TS-11 rejected "the current WAL end as the redo point" because slots of a not-yet-durable group would be skipped; step 2's wait removes that case (same argument as PostgreSQL, whose redo point is the insert position and whose `FlushBuffer` forces WAL first, TS-11 evidence).
  - **Torn-page argument.** A page write in flight at a crash belongs to a page modified after the redo point used by recovery; its first modification after that point logged an FPI, so redo rebuilds it from the FPI and applies later records by page LSN. Pages not modified since were written and synced by that checkpoint. Page checksums detect anything else (TS-12).
- **Triggers**: 15 min or 100 000 commits (unchanged), clean close, backup start, and **WAL bytes since R ≥ 250 MiB**. This also bounds the WAL segment map in RAM and recovery length.
- **Open-group buffer** (m3): records are appended to a fixed 1 MiB buffer reserved from the accountant once at open. When it fills, the committer writes the completed frames to their segment positions after the previous group's sync has returned (it holds the latch, so nobody else appends). The writer thread writes the rest and syncs at group close. A crash can leave frames of an unclosed group on disk; they never form a valid group, because the COMMIT frame is written only after the previous group is synced (TS-09 Ordering).
- **Recovery** (TS-13 changes):
  - Pass 1: read frames from R, validate groups as today (CRC-32C, LSN = position, salt, recorded group start), find the end E of the last valid group; detect a valid group after a corrupt one as corruption (FR-REC-008; fixed frame positions make the forward probe trivial). RAM: one frame.
  - Pass 2: parse records from R to E and redo them through the buffer pool (page-LSN rule; FPIs restore), evicting as needed (all records ≤ E are durable). RAM: the pool plus one record buffer (charged). Removes m8 (a whole group buffered outside the cap).
  - Then: statistics replay (D7), large-commit re-apply (D2), checkpoint (TS-13 step 8). No seed scan (D6), no recount (D7).
- **Expected volume** (arithmetic, not measured): a lone single-edge commit is ~3 leaf records of ~50–100 B plus a commit record, so one 8 224 B frame against ≥ 4 frames (≈ 32.9 KB) today (A§10); grouped commits share frames; FPIs add 8 KiB per page on its first change after each checkpoint.

### References
- PostgreSQL: FPI decision `needs_backup = (page_lsn <= RedoRecPtr)` (`src/backend/access/transam/xloginsert.c:683-697`); redo applies a record only if `lsn > PageGetLSN(page)`, else `BLK_DONE` (`xlogutils.c:450-453`); nbtree insert redo re-runs `PageAddItem` on the page (`src/backend/access/nbtree/nbtxlog.c:177-187`); records span WAL pages with `xlp_rem_len` / `XLP_FIRST_IS_CONTRECORD` (`src/include/access/xlog_internal.h:46-50, 75`); checkpoint by WAL volume `XLogCheckpointNeeded` from `max_wal_size` (`xlog.c:2251-2280, 2364-2370`; default 1 GB, `postgresql.conf.sample:284`). PostgreSQL licence. **Adopted:** all of the core mechanism.
- LevelDB log: records in fixed blocks, fragments FULL/FIRST/MIDDLE/LAST, resync at the next block after corruption (`/tmp/leveldb/doc/log_format.md:3-17, 59-61`). BSD. Studied; lpg's fixed frames already give block boundaries, and group validity makes fragment types unnecessary.
- Neo4j volume trigger `db.checkpoint.interval.volume = 250MiB` (N§5.1, `GraphDatabaseSettings.java:590-593`): adopted as a behaviour default only (project rule "adopt Neo4j/Memgraph defaults"); the mechanism's origin is PostgreSQL `max_wal_size`.
- ARIES (Mohan et al., TODS 1992) page-LSN redo: background; the PostgreSQL code above is the verified citation.

### Rejected
- **Full page images per page per group** (today): ≥ 8 224 B per changed page per group (M9).
- **Doublewrite buffer** (InnoDB, GPL, study-only): every page written twice plus an extra sync and a recovery pass; TS-10 already rejects it; the FPI rule reuses the image code lpg already has.
- **Byte-range page diffs**: an insert into a packed, prefix-compressed leaf shifts every later byte, so the diff averages half a page.
- **Logical-only redo** (Neo4j record commands, N§4.3): B+tree splits are not idempotent at the logical level; Neo4j needs fixed record offsets and reverse recovery (N-row 32).
- **Variable-length frames / LevelDB fragment types**: TS-09 rejects variable frames; with fixed frames and frame-level group validity they add nothing.
- **Recovery that buffers a whole group** (today): outside the cap (m8).

---

## D5. Free space management (B2)

### Decision
Keep the persisted FIFO trunk chain, which already is the free list (`src/storage/freelist.rs:5-23`), and **delete the in-memory free-page set**. Reuse gating moves into the trunks: each trunk records the highest write-batch number among its entries. RAM: two page numbers and two counters. **No file shrink in this sprint.**

### Design
- **Trunk layout** (format 2): `next` (8), `entries` (4), `taken` (4), **`max_batch` (8)**, then page numbers; `TRUNK_CAP` 1 019 → 1 018. Page 0 adds the **tail trunk** and the **free page count** (`HDR_SET`, D4).
- **Free** (in batch `b`): append to the tail trunk; set `max_batch = b`; when the tail trunk is full, take a page from the reserve as the new tail (a freed page never becomes a trunk, TS-05).
- **Allocate**: take from the head trunk iff `head.max_batch ≤ fence`, where fence = minimum registered value of `Readers` (`src/storage/freelist.rs:410`), unchanged; else take from the reserve (TS-05). A head trunk whose entries are all taken is itself reused.
- **Batch numbers persist across opens.** At open, the batch counter starts at `tail.max_batch + 1`; no reader exists at open, so every listed page is reusable (today's rule, `freelist.rs:28-30`). Open reads page 0 and two trunks: O(1), not O(free pages).
- **Bound of the coarser gate.** Pages of a trunk become reusable when its newest entry does, so at most one trunk (1 018 pages, about 8 MiB) is delayed beyond today's per-page rule.
- **Undo** (TS-16 step 6): trunks and page 0 are pages, restored from page copies; the in-memory journal shrinks to the two cursors.
- **Integrity check** streams the trunk chain (membership, TS-12).

### File shrink: deferred
No requirement of this sprint needs it; freed pages are reused, so the file does not grow without bound. Shrinking needs either page relocation (SQLite auto-vacuum pointer maps) with B-link readers holding page numbers, or a membership bitmap plus a trailing-truncate pass (PostgreSQL truncates trailing empty heap pages after VACUUM, `src/backend/access/heap/vacuumlazy.c:34`). Both add structure for no stated requirement (NFR-SIMP-001). Reopen it if a requirement on disk usage after mass deletes is set.

### References
- redb: "pending free tree: mapping from transaction ids to the list of pages they freed" (`/tmp/redb/docs/design.md:15`), reused "only after all read transactions … have completed" (`design.md:390-394`). Apache-2.0/MIT. **Adopted:** freed pages on disk, tagged by freeing transaction, gated by the oldest reader.
- LMDB: free pages kept in a tree keyed by freeing transaction, reused below the oldest reader (TS-05 evidence, `mdb.c:2640-2656, 2802-2812`). OpenLDAP licence (permissive).
- SQLite free-list trunks (`src/btreeInt.h:206-215`, cited in `freelist.rs:6-7`): on-disk list, no RAM set. Public domain.
- PostgreSQL FSM (`src/backend/storage/freespace/README:6-19`): tracks partial free space per page; not needed, lpg allocates whole pages.

### Rejected
- **In-memory set** (today): 8 B per free page, outside the cap (B2).
- **Free bitmap with a summary**: still needs a separate pending structure for freed-but-not-reusable pages; more format for no added requirement.
- **PostgreSQL-style FSM**: solves partial-page fill, which B+tree allocation does not have.

---

## D6. GC queues (B3) and the crash seed scan (M8)

### Decision
A per-database **garbage tree** (unstamped B+tree, fixed tree id assigned at create in format 2), keyed `(deleted_ts BE64, tree BE64, key)` with empty values, receives one entry for every delete stamp and every dropped tree, **in the same batch as the stamp** (so it is logged and atomic with the commit). GC consumes it in key order up to the horizon. The RAM queues and the seed scan are deleted. Dropped trees are freed incrementally.

### Design
- **Writers.** Every commit batch (small or large path) adds `(c, tree, key)` for each entry it delete-stamps: element deletes, adjacency deletes, derived index deletes, catalog deletes, and D1 version entries (`deleted = c`). A tree drop adds `(c, DIRECTORY, tree_id)`.
- **GC pass** (thread `lpg-gc`):
  1. Compute horizon H (TS-14 snapshot registry, unchanged).
  2. **Outside the latch**: read the next chunk of at most 1 024 garbage entries with `deleted_ts ≤ H` by a cursor from the left (D9), and pre-read the target leaves (warms the pool).
  3. **Under the latch**: for each entry, remove the target if it still carries a delete stamp ≤ H (today's rule, TS-14) and free its overflow chain; remove the garbage entry; one internal batch per chunk (TS-09 Members).
  4. Repeat while entries ≤ H remain.
- **Dropped trees.** `free_tree` (`src/storage/btree/write.rs:753`) today frees a whole tree in one batch, whose page copies and journal grow with the tree. New: a resumable post-order walk, at most 1 024 pages per internal batch. The walk cursor (the high key of the last fully freed subtree) is stored in the tree's drop marker value in the directory (TS-05 Directory entry), so a crash resumes. Inner pages are freed only after all their children; resume descends from the root by the cursor key, through inner pages not yet freed. The directory entry and the garbage entry are removed in the batch that frees the root.
- **Crash.** The garbage tree is complete by construction: each garbage entry is in the same group as its stamp. A GC batch lost with its group leaves both target and garbage entry, so the next pass redoes it. **No seed scan**; `Mvcc::unseeded` and its clean-shutdown coupling (TS-14 Seed scan; TS-11) are removed. After recovery H is the highest commit, so GC drains every entry by a range read.
- **Invariant (checked by the integrity check):** every entry with `deleted_ts > 0` in a stamped tree, and every dropped tree, has exactly one garbage entry, and vice versa (an orphan garbage entry is legal only transiently inside a batch).
- **RAM.** One chunk (charged). Fixes the uncharged queues and the per-pass `retain` over the whole queue under the latch (A§8.4).

### References
- Neo4j buffers deleted ids until a safe point and offloads the buffer to non-fsynced disk segments cleared at start (N§3.1, `BufferingIdGeneratorFactory.java:55-56, 183-185`; `DiskBufferedIds.java:68-137`): study-only (GPL). Non-GPL origin of the "horizon-gated reuse queue on disk" idea: redb's pending-free tree (`design.md:15, 390-394`) and LMDB's free tree (D5). **Adopted:** horizon-gated work queue persisted in a tree; unlike Neo4j, logged, so no restart trick and no scan.
- PostgreSQL VACUUM bounds dead-tuple memory by `maintenance_work_mem` and runs repeated index passes (`vacuumlazy.c:110, 294-304`), and finds work by scanning heap pages not marked all-visible (`visibilitymap.c:25-30`). Studied; rejected below.

### Rejected
- **RAM queue** (today): uncharged, unbounded (B3).
- **Non-durable spill segments plus a seed scan after a crash** (Neo4j-style): the crash-open scan stays O(database) (M8).
- **VACUUM-style page sweeps guided by a visibility bitmap**: O(pages with garbage) reads per cycle and a second per-page structure to maintain on every change.

---

## D7. Counts and statistics (M8; M6 label-change scan)

### Decision
1. **Exact counts by logged deltas.** Each commit logs a `STATS_DELTA` (node count per label; edge count per (label, type, direction); entry count per ONLINE index). The statistics tree is written at the checkpoint's redo point with the last included `commit_ts` S. Recovery adds the deltas of recovered commits with `commit_ts > S`. **No recount at open.**
2. **Degree tree for dense nodes**, per graph, unstamped, keyed `(node, dir, type)`, value `(count, last_commit_ts)`, kept only for nodes whose total degree reached **T = 256** (provisional). A label change adjusts edge counts from these entries (dense) or from a scan of at most T adjacency entries (sparse).
3. **Distinct-key counts leave the commit path**: a background job recounts an index's distinct keys at a snapshot when its updates since the last count exceed 5 % of its entries.

### Design
- **Delta.** Computed from the write set and the latest committed labels (D8), summed per commit; schema-sized map. Small path: a `STATS_DELTA` record in the commit's group. Large path: in its COMMIT record.
- **Checkpoint.** The statistics batch is built in the same latched section that fixes R (D4 step 1), so every commit with `commit_ts > S` has its delta at LSN ≥ R. Replay is idempotent by `commit_ts`.
- **Degree tree.** On each edge create or delete, for each endpoint `n`: if `n` has degree entries, apply ±1 to `(n, dir, type)` and set `last_commit_ts = c`; otherwise, if this create brings `n`'s adjacency count to T (known from the scan below), create `n`'s degree entries by one scan of `n`'s adjacency prefix (≤ T entries, under the latch on the small path). Entries are never removed while `n` lives; GC removes them when `n` is collected. Label change of `n`: dense → read `n`'s degree entries (O(types of n)); sparse → scan `n`'s adjacency prefix (< T entries, about one leaf at the measured 19.7 B/edge, TS-06 evidence).
- **Distinct keys.** A sorted index is in key order, so one cursor pass counts distinct value prefixes exactly with O(1) RAM (`prefix_of`, `src/index/mod.rs:513`). The job runs on a snapshot with the ring strategy (D10). Its trigger counter (updates per index since the last count) is part of the statistics. The exact `live_with_prefix` scans under the latch (`src/index/mod.rs:621-645`) are removed.
- **Integrity check** keeps its exact recount (TS-12), and adds: the degree entries of every dense node equal its adjacency counts.

### References
- PostgreSQL ANALYZE samples in the background (`src/backend/commands/analyze.c:1316, 1336-1394`, Vitter reservoir) and keeps estimates, not exact counts; pgstat statistics are not crash-replayed (trained knowledge, UNVERIFIED file detail). **Adopted:** background statistics for selectivity.
- Neo4j: count deltas logged with each transaction and replayed idempotently by transaction id (N§8, `GBPTreeGenericCountsStore.java:86-99`, `TxIdInformation.java:41-43`); degrees kept per (group, direction) for nodes above a threshold (`RelationshipModifier.java:59`; dense at 50, `GraphDatabaseSettings.java:794-799`); sampling after 5 % updates (`GraphDatabaseSettings.java:626-642`). Study-only (GPL). Non-GPL origin of logged-delta replay: the standard redo principle (log the change, replay what the checkpointed value's watermark lacks; ARIES, background). The 5 % threshold is adopted as a behaviour default.
- Memgraph keeps approximate counts and computes `count()` by scanning (memory note "memgraph-counts-and-analyze-graph"; BSL; negative reference for exactness).

### Rejected
- **Exact recount after a crash** (today): O(database) before open returns (M8).
- **Degree entries for every node**: two more leaf writes per edge for every edge, while label changes on sparse nodes cost ≤ T entries.
- **Label-change adjacency scan of the whole prefix** (today, `src/storage/graph.rs:693-760`): O(degree) under the latch (M6).
- **Exact distinct-key maintenance on commit** (today): prefix scans under the latch.

---

## D8. Commit-path concurrency (M6)

### Decision
Move the commit's **disk reads** before the commit latch; keep every **page change**, validation and sequencing under it. Each moved read is either of data the committer holds locked (stable), or is validated under the latch against the committed write-key sets (D3); a failed validation recomputes under the latch.

### Design (small path)
- **Pre-latch phase** (after the last statement, locks already held), at read point `p` = highest published `commit_ts`, registered as a pre-latch window so D3 retains write-key sets after `p`:
  1. **Index derivation** (`derive`, `src/index/mod.rs:683-834`): reads the latest committed version of each written record. Stable: every written key is X-locked by this transaction (TS-15 "a write takes X on its key", `transactions-and-recovery.md:250`), and a previous holder releases only after publishing (TS-16 step 10), so no other commit can change the record until this commit ends. Record the catalog version used.
  2. **Unique-value check** (`unique_violation`): stable under the `(constraint, value)` X lock (TS-15).
  3. **Statistics delta** (D7): labels of written nodes are stable (X-locked). Labels of edge endpoints that this transaction does not write (it holds only existence S) and the degree entries or adjacency prefix of a node whose label changes are **not** stable: record them as validation intervals (the endpoint's node-tree key; the node's adjacency and degree prefixes).
  4. **Prefetch** the leaves the batch will change (a descent per key; semantics-free). Optional; its benefit is a timing question, not validated this sprint.
- **Under the latch**: draw `c`; validate the read set (serializable); **validate the pre-latch intervals** against write-key sets of commits in `(p, c)` (exact and summarised, D3). Any overlap, or a changed catalog version, re-runs the affected computation under the latch (reads the latest committed state, as today). Then apply (D1 order), join the group, release.
- **GC** (D6): reads outside, removal under the latch with the stamp re-check.

### Correctness argument
- Serial order is unchanged: `commit_ts` drawing, validation and page changes all stay inside the latch, in that order (TS-16 steps 3–7).
- A derived value computed before the latch equals the one computed under it iff no commit in `(p, c)` changed its inputs. Locked inputs cannot change (2PL until step 10). Unlocked inputs are covered by the write-key sets of every commit in `(p, c)`: every key a commit writes is in its write-key set (TS-15 Write keys; adjacency keys of an edge include its endpoints' prefixes; derived index writes included). Summaries only widen. So a changed input is always detected (no false negative); a false positive only causes a recompute.
- Caveat to verify in T9: a degree entry (D7) is written by edge commits, and its key `(node, dir, type)` must be in their write-key sets; the degree tree's writes are therefore registered as write keys like any batch entry.
- Catalog changes are detected by the version check.

### References
- Neo4j builds commands and reads before images before the log append, which is the only serialised step (N§4.2-4.4, `RecordStorageEngine.java:431-488`): study-only (GPL). Non-GPL origin of "derive outside, validate at commit": optimistic validation (Kung & Robinson 1981, trained knowledge) and lpg's own backward validation (TS-15; HyPer, D-HYPER §3).
- PostgreSQL prepares everything a WAL record needs before the critical section (`src/backend/access/transam/README:439-446`, cited in TS-16).

### Rejected
- **Parallel apply under page latches**: TS-16 rejects it; groups need a consistent cut, and no measurement shows the serial apply limits a requirement.
- **Locking endpoint content (S) for edge creators**: would make property updates wait for edge creation and add deadlocks.
- **Re-reading under the latch without validation**: still a possible miss per commit at 1–10 % cache.

---

## D9. Unbounded scans and high-degree adjacency (B1)

### Decision
Replace every materialising scan with a **streaming transaction cursor** that holds at most one leaf's copied entries and one value, merges own writes (D2), and is charged to its statement.

### Design
- `Transaction::cursor(tree, lo, hi, mode) -> TxCursor`, `next() -> Option<(key, value, stamps)>`. Underneath, the B-link scan already copies one leaf under its latch and continues at the recorded right link (TS-06 Concurrent readers; `src/storage/btree/mod.rs:693-782`). The transaction layer applies snapshot visibility per base key (D1) and merges own writes. The leaf buffer is reserved from the statement's memory (`Held`).
- **Page-reuse registration** (m7): a cursor re-descends from its position every 64 leaves, withdrawing and re-registering, so a long scan does not block page reuse for its whole length (today one registration for the scan, `btree/mod.rs:748`).
- `scan_chunk(…, usize::MAX, …)` (`src/tx/mod.rs:617`), `scan_range` (`:596`), `scan_prefix` (`:579`) and the unlimited `index_scan` / `index_within` become cursor users. Callers (A§8.2):
  - `Database::check_integrity` data counts (`src/api/database.rs:631-645`): count by cursor.
  - `point.nodesWithinDistance` / `point.edgesWithinDistance` without a point index (`src/proc/builtin.rs:458-512`): filter by cursor.
  - `Expand` (`src/query/exec/ops.rs:515`; `src/storage/graph.rs:615-634`): pull adjacency in batches of `BATCH` = 1 024 from a cursor kept in the operator state.
  - `delete_node` (`src/storage/graph.rs:456-462`): delete edges in chunks of 1 024; each chunk resumes the cursor from the last key, so writes added by the chunk do not disturb iteration.
  - `index_within` (`src/index/mod.rs:1288-1328`): one cursor per Hilbert range.
  - `index_scan_chunk` (`index/mod.rs:1219-1272`): own writes handled once per scan (D2), fixing m5.
- Bulk scans (whole-tree ranges; integrity check; sampling; GC garbage scan; projection reads; export) pass `mode = Bulk` for the ring strategy (D10).

### References
- PostgreSQL index and heap scans are pull-based iterators holding one page at a time (`src/backend/access/nbtree/README:88-101`, cited in TS-06). SQLite and Turso B-tree cursors likewise (`/tmp/turso/core/storage/btree.rs`). Pattern, no copy.

### Rejected
- **Charging the materialised `Vec`**: bounds RAM by failing the statement; a scan larger than the cap must stream.

---

## D10. Buffer pool and caches

### Decisions
1. **Background cleaner** with a free-frame reserve (m1). A thread `lpg-cleaner` keeps `F = clamp(frames × 5 %, 30, 100 000)` clean, unpinned, unmapped frames on a free list. It runs its own clock hand: writes dirty frames whose page LSN is durable (WAL-before-data unchanged), then unmaps frames with usage 0. It wakes when the free list drops below F, and at least every 200 ms. Faulting threads take a free frame first; the synchronous sweep stays as fallback. Errors set the unusable latch as any write failure does (TS-12).
2. **Scan resistance** (m2): a cursor in `Bulk` mode uses a **ring** of 32 frames (256 KiB at 8 KiB pages). A page it loads enters the ring with usage 0; on its next miss the cursor reuses its oldest ring frame if unpinned and clean (or dirty with a durable LSN, written first); otherwise it drops that frame from the ring and takes a normal victim. Hits on pages outside the ring do not increment usage.
3. **Eviction policy kept**: clock sweep, usage cap 5 (TS-08). No evidence favours another policy; 2Q/ARC/CLOCK-Pro would need measurement this sprint excludes (UD6).
4. **OS page cache vs direct I/O: deferred.** Reasons: (a) its benefit is throughput and memory headroom, which needs measurement on persistent storage, excluded this sprint (UD6, CLAUDE.md `/tmp/lpgram` rule); (b) `pread`/`pwrite` file pages in the kernel cache are not mapped into the process, so they do not count in the process RSS that the UD6 check measures (cgroup memory accounting does count reclaimable page cache: a deployment note, not a cap violation); (c) it needs page-aligned buffers in the pool (`#[repr(align(4096))]`, TS-08 "Known consequence"), a pool change with no correctness benefit.
5. **Cache invalidation strategy** (every cache):

| Cache | Replacement | Invalidation | Charged | Reason |
|---|---|---|---|---|
| Buffer pool | Clock, usage 0..5; ring for bulk cursors | None: single copy of each page; dirty pages written back after their WAL is durable | Yes (frames, page table) | A page has one location; staleness is impossible, so TTL or invalidation adds nothing |
| Catalog / schema cache | None (fully resident) | **Write-through on change**, under the commit latch, at apply | **Yes** (new) | Schema-sized; must never be stale, because commits derive from it |
| Token maps | None (resident, append-only) | Write-through at token creation | **Yes** (new) | Grows with distinct names, which an application can make data-sized; charging keeps the cap honest |
| Statistics map | None (resident) | Write-through at apply; persisted at checkpoint; replayed by deltas (D7) | **Yes** (new) | Schema-sized keys |
| Degree, garbage, free list | Through the pool | Pages | — | On disk (D5–D7) |
| Plan cache | **None exists; none added** | If one is added later: bounded entry count, charged, cleared on catalog version change, replanned on statistics divergence | — | No requirement (NFR-SIMP-001) |
| OS page cache | Kernel | Kernel | No (outside the process) | Deferred (4) |

**TTL is rejected for every cache**: correctness comes from single copies and write-through, so a TTL can only serve stale data or evict useful data on a timer; neither PostgreSQL nor Neo4j uses a TTL on the storage path (N§10).

### References
- PostgreSQL bgwriter `BgBufferSync` (`src/backend/storage/buffer/bufmgr.c:3847-3858`; `bgwriter_delay = 200ms`, `bgwriter_lru_maxpages = 100`, `bgwriter_lru_multiplier = 2.0`, `postgresql.conf.sample:205-207`). PostgreSQL licence. **Adopted:** the mechanism and the 200 ms period.
- Neo4j background evictor with `keepFree = clamp(5 %, 30, 100 000)` (N§1.5, `MuninnPageCache.java:145, 457-464`): study-only; the reserve size is adopted as a behaviour default (project rule), the mechanism's origin is the PostgreSQL bgwriter.
- PostgreSQL ring buffers: `BAS_BULKREAD` 256 KB (`src/backend/storage/buffer/freelist.c:428-461`); rationale and dirty-ring handling (`src/backend/storage/buffer/README:213-243`). **Adopted.**
- Clock with usage cap 5: PostgreSQL (TS-08 evidence).

### Rejected
- **`PF_TRANSIENT`-style no-increment only** (Neo4j): the scan still advances the shared clock hand and decrements hot pages; the ring keeps the scan inside its own frames.
- **LRU lists**: TS-08 already rejects them.
- **Direct I/O now**: see (4).

---

## D11. Default label and edge-type lookup indexes (M7)

### Decision
Every graph is created with **one node-label lookup index and one edge-type lookup index** (FR-IDX-001 kind "lookup"), ONLINE from creation, droppable like any index. The planner uses them for label and type scans.

### Design
- Created in the graph-creation commit (catalog definitions plus empty trees), and at database create for the default graph (format 2 bootstrap, TS-05 Create). Bulk and fast loads build them with the other indexes (TS-18, TS-26).
- **MVCC**: unchanged machinery. Entries `(token, element)` are stamped immutable entries (`src/index/mod.rs:12-20`): label add = put with `created = c`; label remove = delete stamp at `c` (plus garbage entry, D6); re-add after remove = re-put over the delete-stamped entry, creating a D1 version entry. Edge types never change, so edge-type entries are put at edge creation and delete-stamped at edge deletion.
- Planner: `AllNodesScan + label filter` becomes a lookup-index scan when the index is ONLINE at the snapshot (`src/query/plan/mod.rs:434`); the same for edge types.
- Names follow Neo4j's default token indexes (behaviour default).

### References
- Neo4j creates token lookup indexes for nodes and relationships at database creation (N§7.2, `Database.java:797-829`): behaviour default only (project rule); no code is involved.

### Rejected
- **Bitmap-valued token index** (Neo4j `TokenScanValue`, N-row 40): no per-bit stamps for MVCC.
- **No default** (today): label-filtered matches scan every record with its inline properties (M7).

---

## D12. Shared spill-file facility

### Decision
One component, `storage::spill`, owning the directory **`<database>/tmp/`**, used by the write-set runs (D2), the external sorter (`src/storage/sort.rs`, moved onto it), and later by query-operator and projection spill. D3 and D6 do not need it (summaries; garbage tree).

### Design
- **Storage trait** (TS-03): add `create_dir(&self, path) -> io::Result<()>` (`AlreadyExists` accepted by callers). Existing `list` and `remove` serve the rest. Implement in `FsStorage` (`src/storage/fs.rs`), the fault-injection storage (`src/storage/fault.rs`) and test storages.
- **Lifecycle.** Create and open call `create_dir(<db>/tmp)`; open removes every file in it (one `list`), after `CONTROL` is read (TS-05 Leftovers). No `sync_dir`: nothing in it must survive a crash. Root-level `sort-temp-*` files of format 1 are not a concern (format 1 is refused, UD5).
- **Naming.** `<kind>-<n>`, `n` from a per-open `AtomicU64`; kinds `ws` (write-set run), `sort`. Created with `create` (create-new), so a collision is a bug, not a silent overwrite.
- **`SpillFile`**: append-only writer through a 64 KiB buffer reserved from the accountant; blocks framed `[len u32][crc32c u32][payload]`; reader with a positioned block cache of one block per open cursor; removed on `Drop`, on abort and on any error. A CRC failure fails the statement (the file is private; the database stays usable, because no shared state is affected).
- **`RunWriter` / `RunReader`**: sorted records (today's sorter record format: 2-byte key length, 4-byte value length, key, value, `sort.rs:34-36`), then an 8-byte offset per record, then a footer (record count, offset-array position, first and last key, CRC). Point lookup by binary search over the offset array; range cursor from a lower bound.
- **Quota accounting.** Spill users decide to spill from their memory reservations (the accountant enforces the cap; D2's quota Q; the sorter's reservation). Disk bytes are not part of the memory cap; they are reported by a metric. ENOSPC on a spill write fails the statement with the storage-full GQLSTATUS (FR-REC-007) and removes the file. No disk quota (PostgreSQL's `temp_file_limit` defaults to unlimited, `postgresql.conf.sample:182`).

### References
- PostgreSQL temporary files in a dedicated directory `pgsql_tmp` (`src/include/common/file_utils.h:63`; `OpenTemporaryFile`, `src/backend/storage/file/fd.c:1715-1786`), removed at start (`RemovePgTempFiles`, `fd.c:3324`); logical tapes in temporary files (`src/backend/utils/sort/logtape.c:4-33`). **Adopted.**
- PostgreSQL reorder-buffer spill directory cleaned at startup (D2).

### Rejected
- **Files at the database root** (today's `sort-temp-*`): UD4 requires a subfolder.
- **Anonymous temporary files outside the database directory** (`tempfile`): bypass the storage abstraction (FR-STO-002).

---

## D13. Memory accounting

### Decision
Every RAM structure is charged to the accountant, or proven independent of data size. After D1–D12, the list is:

| Structure | Bound | Status |
|---|---|---|
| Buffer pool frames + page table | `cap / 8192` slots, buffers charged | Charged (unchanged) |
| Free-frame reserve (D10) | Inside the pool | Charged |
| Ring frames (D10) | 32 per bulk cursor, inside the pool | Charged |
| WAL open-group buffer (D4) | 1 MiB fixed | **Charged once at open** (today outside the cap, about 2× the pool, TS-08) |
| Recovery (D4) | Pool + one record buffer | Charged (today a whole group outside the cap, m8) |
| Free list (D5) | Two cursors | Constant (today 8 B per free page outside the cap, B2) |
| Old versions (D1) | 0 | On disk |
| Write sets (D2) | ≤ Q in memory + per-run buffers (≤ 8 runs) | Charged |
| Lock table | Per entry; bounded per transaction by escalation (D2) | Charged |
| Read sets | Merging rule (TS-15) | Charged (unchanged) |
| Committed write-key sets + summaries (D3) | Qw + schema-sized summaries | Charged |
| Snapshot and page-reuse registries | 256-slot blocks, one per 256 concurrent registrations | **Charge each overflow block** (new); not data-sized |
| GC chunk (D6) | 1 024 entries | Charged |
| Garbage, degree, statistics trees | Pool | — |
| Catalog cache, tokens, statistics map (D10) | Schema-sized; tokens can grow with names | **Charged** (new) |
| Cursors (D9) | One leaf + one value per cursor | Charged to the statement |
| Commit batch, page copies, derived writes (small path) | ≤ frames/8 entries by D2's selection rule | Charged (unchanged) |
| Large-path streams (D2) | Sorter reservation + run buffers + 1 MiB WAL buffer | Charged |
| WAL segment map | ≤ 250 MiB / 16 MiB + recycled segments | Bounded by the volume trigger (D4), independent of data size |
| Spill-file metadata (D12) | Per file: footer + one block buffer | Charged |
| Query blocking operators, algorithm projection | Charged, fail at cap | Unchanged; their spill is out of scope (later study) |
| OS page cache | Kernel | Outside the process (D10) |
| Backup/restore/migration copy buffer | 1 MiB fixed, no open database | Unchanged (TS-08) |

### Validation (UD6)
A test that measures, on databases of size N and 4N (N ≫ cap; for example cap 32 MiB, N 512 MiB), for each workload: (1) clean open; (2) open after a crash (handle dropped, FR-DB-009) with many deleted and updated entries; (3) full node scan and label scan; (4) `Expand` of one node of degree 10⁶; (5) one transaction updating every node (spill and large path); (6) mass delete, GC, reopen; (7) a long reader during heavy updates (versions on disk); (8) `check_integrity`; (9) `point.nodesWithinDistance` without an index. It asserts: the accountant's peak never exceeds the cap; the process peak heap (`allocation-counter`, already a dev-dependency, `Cargo.toml:42`) and `VmHWM` at 4N exceed those at N by at most a fixed tolerance recorded with the result (honest: measured, not assumed). Data files may live in `/tmp/lpgram`: the check measures process memory only, which tmpfs does not affect; peak space is measured and reported (CLAUDE.md).

---

# Implementation tasks

Ordering: the two specification tasks first (each written at once, CLAUDE.md "Documentation"), then the code tasks in dependency order. "Deps" lists hard dependencies. Tests run per task, limited to its impact radius (CLAUDE.md "Tests"). Every task records its reference study in `rmp` with citations (project memory). All format changes land under one format version, 2 (UD5).

### S1. Functional specification update
- **Need:** make the functional specification state UD2, UD3, UD5, UD6 and D11.
- **Files:** `docs/functional-spec/functional-requirements.md`, `non-functional-requirements.md` if touched, the README hub.
- **Changes:**
  - FR-LIM-005: replace. Old MVCC versions are kept on disk; RAM holds them only as cache; no other transaction is aborted to release them.
  - FR-LIM-007: replace. A transaction's writes may exceed the cap; over a quota they spill to a private temporary file and never reach shared pages before commit.
  - FR-STO-001: drop "the writes of one transaction are bounded by the memory cap"; keep the algorithm-run bound (FR-ALG-004, outside this study); add an acceptance: accounted memory never exceeds the cap and does not grow with database size (UD6).
  - FR-LIM-003: the cap covers the cache, query execution and every other in-memory structure of the crate; old versions are no longer an in-memory user.
  - FR-IMP-002: a transactional import is no longer bounded by the cap.
  - FR-IDX-001: each graph is created with a node-label and an edge-type lookup index.
  - FR-OPS-004: opening a database of an older format fails with a "migration required" error; no migration from format 1 exists.
  - FR-TX-008: serialisation failures may also arise from summarised write-key sets (D3).
  - FR-TX-005 note: a transaction that spills takes graph-level write locks (D2).
- **Acceptance:** `specification-manager` audit reports no contradiction among FR-STO-*, FR-LIM-*, FR-TX-*, FR-IDX-001, FR-IMP-002, FR-OPS-004.
- **Deps:** none.

### S2. Technical specification update
- **Need:** make the technical specification describe D1–D13.
- **Files:** `docs/technical-spec/interfaces.md` (TS-03), `storage.md` (TS-05, TS-06, TS-08, TS-12), `transactions-and-recovery.md` (TS-09, TS-10, TS-11, TS-13, TS-14, TS-15, TS-16), `catalog-and-indexes.md` (TS-17, TS-18), `operations.md` (TS-26, TS-28), `quality-and-testing.md` (TS-30), `architecture.md` if module lists change.
- **Changes:** TS-03 `create_dir`; TS-05 `tmp/` subfolder (replaces "no subdirectory" and its rejection), free list without RAM set, catalog key encoding, key size 1 016 for stamped trees; TS-06 version entries and tag bit 3; TS-08 accountant users and the shrunk outside-cap list, cleaner, ring, direct-I/O deferral; TS-09 record stream and record kinds; TS-10 FPI after redo point; TS-11 redo point under the latch, statistics at R, volume trigger; TS-12 new invariants (garbage completeness, degree entries, version entries); TS-13 two-pass recovery, statistics replay, large-commit re-apply, no seed scan, no recount; TS-14 in-tree versions, garbage tree, write-set spill, removal of "No escape from the cap"; TS-15 summaries, lock escalation; TS-16 pre-latch phase, large path; TS-17 deltas, degree tree, distinct-key job; TS-18 default lookup indexes, own writes per scan; TS-26 FPI horizon during backup, spill files; TS-28 format 2 without migration; TS-30 RAM-bound test.
- **Acceptance:** `technical-writer` audit: every changed TS cites its evidence; no stale reference to the RAM version store, the seed scan, the recount or the in-memory free set.
- **Deps:** S1.

### T1. Spill-file facility (D12)
- **Files:** `src/storage/mod.rs` (trait), `src/storage/fs.rs`, `src/storage/fault.rs`, test storages under `src/test_support/`, new `src/storage/spill.rs`, `src/storage/sort.rs`, `src/storage/engine.rs` (create/open/leftovers).
- **Requirements:** FR-STO-002, FR-REC-007, UD4.
- **Approach:** as D12; `Sorter` writes its runs through `SpillFile`.
- **Acceptance tests:** a file left in `tmp/` is removed by open; `create_dir` on an existing directory is accepted; a run round-trips with point lookups and range cursors over 10⁵ records; a flipped byte fails the reading statement with a CRC error and leaves the database usable; ENOSPC from the fault storage fails the statement with the storage-full GQLSTATUS and removes the file; existing sort tests pass unchanged.
- **Deps:** S2.

### T2. Format version 2 baseline
- **Files:** `src/storage/page.rs`, `src/storage/control.rs`, `src/storage/datafile.rs`, `src/storage/btree/node.rs` (tag layout), `src/catalog/mod.rs` (`name_key`, `MAX_NAME`, bootstrap tree ids), `src/storage/btree/mod.rs` (`MAX_KEY` check for stamped trees), `src/ops/migrate.rs`.
- **Requirements:** FR-OPS-004, UD5.
- **Approach:** bump the format version; open of version 1 fails with a distinct "migration required" error; tag bit 3 reserved for version entries (`len = tag >> 4`); self-delimiting catalog names; stamped base keys ≤ 1 016 bytes; fixed tree ids for the garbage tree and per-graph degree trees and default lookup-index trees reserved at create.
- **Acceptance tests:** a version-1 file is refused with that error and left unchanged; catalog names that are prefixes of each other ("ab", "abc") list, resolve and drop correctly; a 1 017-byte stamped key fails with `InvalidArgument`; all existing catalog and B+tree tests pass.
- **Deps:** S2.

### T3. In-tree version entries (D1)
- **Files:** `src/tx/versions.rs` (removed), `src/tx/mod.rs` (read path, scans), `src/tx/commit.rs` (apply order, undo), `src/tx/mvcc.rs`, `src/storage/btree/{mod.rs,write.rs,node.rs}` (version-entry put, overflow ownership), `src/storage/check.rs` and `src/storage/graph.rs` (raw scans skip version entries), `src/index/build.rs` (element scan).
- **Requirements:** FR-TX-001, FR-TX-003, FR-TX-004, FR-TX-006, new FR-LIM-005.
- **Approach:** as D1.
- **Acceptance tests:** snapshot reads and scans at every snapshot between N updates of one record return the value of that snapshot, with the record value in an overflow chain and inline; a reader concurrent with an update never sees "absent" (loom or deterministic interleaving of steps 2–3 of the apply order); an undone batch leaves no version entry; a crash with live readers then reopen leaves only garbage version entries; the RAM accountant shows no per-update charge; existing MVCC suites pass.
- **Deps:** T2.

### T4. Garbage tree, chunked GC, incremental tree free (D6)
- **Files:** `src/tx/gc.rs`, `src/tx/mvcc.rs` (queues and `unseeded` removed), `src/tx/commit.rs` (garbage entries in the batch), `src/storage/btree/write.rs` (`free_tree` incremental), `src/storage/engine.rs` (close no longer depends on the seed scan), `src/storage/check.rs` (completeness invariant).
- **Requirements:** FR-REC-001, FR-REC-002, FR-LIM-003.
- **Approach:** as D6.
- **Acceptance tests:** after a crash with 10⁵ delete-stamped entries, open performs no tree scan (asserted by a pool page-read counter on the touched trees) and GC drains them; a GC batch lost with its group is redone; dropping a tree of 10⁵ pages frees it in batches of ≤ 1 024 pages, and a crash mid-free resumes and leaks no page (integrity check membership); the completeness invariant holds after randomized workloads; GC memory stays at one chunk.
- **Deps:** T3.

### T5. Free list without the RAM set (D5)
- **Files:** `src/storage/freelist.rs`, `src/storage/datafile.rs` (page 0 fields), `src/storage/btree/bulk.rs` (release uses 1 018), `src/storage/check.rs`.
- **Requirements:** FR-LIM-003, FR-STO-001.
- **Approach:** as D5.
- **Acceptance tests:** open reads page 0 and at most two trunks (pool read counter); pages freed while a registered reader runs are not reused until it ends; after a reopen every listed page is reusable; undo restores both cursors; heap after open is independent of the number of free pages (10³ vs 10⁶ free pages).
- **Deps:** T2.

### T6. WAL record stream, FPI, checkpoint and recovery (D4)
- **Files:** `src/storage/wal.rs`, `src/storage/recovery.rs`, `src/storage/checkpoint.rs`, `src/storage/btree/{write.rs,mod.rs,node.rs}` (record emission, leaf redo), `src/storage/pool.rs` (recovery through the pool), `src/storage/engine.rs` (volume trigger), `src/ops/backup*` (FPI horizon).
- **Requirements:** FR-TX-002, FR-REC-001, FR-REC-002, FR-REC-008, NFR-PERF-003.
- **Approach:** as D4.
- **Acceptance tests:** for every record kind, `redo(before, record) == after` on randomized pages (property test), including frozen-stamp rewrites; torn-page fault injection on data pages written after a checkpoint recovers every acknowledged commit (FR-REC-002 acceptance) and fails without the FPI rule (ablation); a corrupt frame in a synced group followed by a valid group fails the open (FR-REC-008 acceptance); a checkpoint starts after 250 MiB of WAL; recovery heap stays within pool + one record for a 10⁶-record group; the WAL byte count for a lone single-edge commit is one frame (measured by the existing `APPENDED_BYTES` metric, `src/storage/wal.rs:84-85`).
- **Deps:** T2.

### T7. Logged statistics, degree tree, distinct-key job (D7)
- **Files:** `src/catalog/stats.rs`, `src/storage/graph.rs` (stats delta, label change, recount removed from open), `src/index/mod.rs` (distinct-key maintenance removed; job), `src/tx/commit.rs`, `src/storage/checkpoint.rs`, `src/storage/recovery.rs`.
- **Requirements:** FR-REC-001, statistics in TS-17.
- **Approach:** as D7.
- **Acceptance tests:** after crashes at random points, statistics after open equal an exact recount, and open performs no recount (counter); a label change on a node of degree 10⁶ reads only its degree entries; a node crossing T gets correct degree entries; degree replay is idempotent; the distinct-key job's count equals an exact count at its snapshot; the integrity check verifies degree entries.
- **Deps:** T6, T4.

### T8. Write-key-set summaries (D3)
- **Files:** `src/tx/conflict.rs`, `src/tx/gc.rs` (retention), `src/tx/commit.rs`.
- **Requirements:** FR-TX-003, FR-TX-008, FR-TX-009.
- **Approach:** as D3.
- **Acceptance tests:** with Qw forced tiny, every write-skew and read-write conflict scenario of the existing serializable suite still fails (no false negative); memory stays ≤ Qw + summary bound under a long serializable reader and 10⁵ commits; summaries are dropped once the horizon passes.
- **Deps:** S2.

### T9. Pre-latch commit reads (D8)
- **Files:** `src/tx/commit.rs`, `src/index/mod.rs` (`derive`, `unique_violation`), `src/storage/graph.rs` (stats delta inputs), `src/tx/gc.rs`, `src/tx/conflict.rs` (window registration).
- **Requirements:** FR-STO-003, FR-TX-001, FR-TX-003.
- **Approach:** as D8.
- **Acceptance tests:** a deterministic interleaving where a concurrent commit changes an endpoint label between the pre-latch read and the latch produces the same statistics as the old under-latch computation (and wrong ones with validation disabled: ablation); a catalog change between phases triggers re-derivation; under concurrent writers, statistics equal the exact recount after every run; the number of pool misses inside the latch for a commit whose inputs were pre-read is 0 when nothing changed (counter).
- **Deps:** T7, T8, T4.

### T10. Streaming cursors (D9)
- **Files:** `src/tx/mod.rs`, `src/storage/btree/mod.rs`, `src/storage/graph.rs`, `src/query/exec/ops.rs`, `src/proc/builtin.rs`, `src/api/database.rs`, `src/index/mod.rs`.
- **Requirements:** FR-LIM-003, FR-STO-001.
- **Approach:** as D9.
- **Acceptance tests:** each listed caller returns the same results as before on the existing suites; peak statement memory for `Expand` of degree 10³ and 10⁶ differs by at most one leaf (allocation counter); `delete_node` of a node of degree 10⁵ succeeds under a cap smaller than its adjacency; a long scan re-registers every 64 leaves (pages freed meanwhile become reusable before it ends).
- **Deps:** T3.

### T11. Private transaction spill and the large-commit path (D2)
- **Files:** `src/tx/mod.rs` (write set, own-write merge), `src/tx/commit.rs` (path selection, large path), `src/tx/lock.rs` (escalation), `src/index/mod.rs` (own writes per scan), `src/storage/wal.rs` and `src/storage/recovery.rs` (logical records, re-apply), `src/storage/spill.rs`.
- **Requirements:** new FR-LIM-007, FR-REC-001, FR-REC-002, FR-TX-001, FR-TX-005, FR-IMP-002.
- **Approach:** as D2, including the proof of the L1 file-space bound (written in the task log, then property-tested).
- **Acceptance tests:** a transaction writing 8× the cap commits and is wholly visible after commit; reads-own-writes (point, scan, index scan) are correct with 1–8 runs; abort removes every spill file; crashes injected before the COMMIT sync, after it, at random points of the apply and before `L_DONE` give all-or-nothing results after reopen, and the re-apply is idempotent (run twice); a spilled transaction escalates and a concurrent writer of the same graph waits, while readers never wait; the small path still serves ordinary commits; heap stays bounded (allocation counter) through the whole commit.
- **Deps:** T1, T3, T4, T6, T7, T8, T10.

### T12. Background cleaner and ring strategy (D10)
- **Files:** `src/storage/pool.rs`, `src/storage/engine.rs` (thread lifecycle), `src/tx/mod.rs` (cursor mode).
- **Requirements:** FR-LIM-003, NFR-PERF-005 (correctness only this sprint).
- **Approach:** as D10.
- **Acceptance tests:** the cleaner never writes a page whose LSN is not durable (assertion under fault injection); a cleaner write error sets the unusable latch; a bulk scan of a tree 10× the pool leaves the frames of a pre-warmed hot set resident (resident-page counter); faulting threads take free frames when the reserve is non-empty (counter); `loom` model of free-list hand-off.
- **Deps:** T10.

### T13. Default lookup indexes (D11)
- **Files:** `src/catalog/mod.rs` (bootstrap), graph creation in `src/api/session.rs` / `src/catalog`, `src/index/mod.rs`, `src/query/plan/mod.rs`, `src/ops/bulk/*`.
- **Requirements:** FR-IDX-001 (updated).
- **Approach:** as D11.
- **Acceptance tests:** a new database and each new graph list both lookup indexes ONLINE; label scans use them (plan inspection) and return the same rows as `AllNodesScan` with a filter at every snapshot, across label add, remove and re-add; dropping one falls back to the scan; the fast initial load builds them.
- **Deps:** T2, T3.

### T14. Memory-accounting closure and the RAM-bound test (D13, UD6)
- **Files:** `src/catalog/mod.rs`, `src/catalog/stats.rs`, `src/storage/freelist.rs` (registry blocks), `src/storage/wal.rs` (buffer charge), a new test under `src/suites/` or `tests/`, evidence under `docs/evidence/`.
- **Requirements:** FR-LIM-003, FR-STO-001 acceptance (S1).
- **Approach:** charge the catalog cache, tokens, statistics map and registry overflow blocks; run D13's validation.
- **Acceptance tests:** D13's test passes for all nine workloads at N and 4N, with the measured tolerances recorded in `docs/evidence/`; peak `/tmp/lpgram` space reported.
- **Deps:** T1–T13.

### Dependency graph (summary)
```
S1 → S2 → { T1, T2, T8 }
T2 → T3, T5, T6
T3 → T4, T10
T2 + T3 → T13
T6 + T4 → T7
T7 + T8 + T4 → T9
T10 → T12
T1 + T3 + T4 + T6 + T7 + T8 + T10 → T11
T1..T13 → T14
```

---

## Consequences the user should know (no decision needed; stated for honesty)

1. **Writes per update grow on disk.** An update now writes the version entry and a garbage entry besides the record (D1, D6): three leaf operations instead of one, all logged physiologically (D4). Old versions no longer cost RAM. The net I/O effect is unmeasured (no timing this sprint).
2. **A large (spilled) commit excludes other writers** of the database for the whole commit (D2 L2–L6), and a spilled transaction excludes other writers of its graphs from its first spill (escalation). Readers are never affected.
3. **False serialisation failures can rise** under memory pressure on write-key sets (D3), as FR-TX-008 permits.
4. **Stamped keys shrink by 8 bytes** (1 016 B) to make room for version suffixes (D1, T2).
5. **File shrink and direct I/O are deferred** with reasons (D5, D10).

## Unverified items

- InnoDB undo/purge, doublewrite and WiredTiger history-store details (study-only, trained knowledge).
- LeanStore, Cahill et al., Ports & Grittner, Gray & Reuter, Kung & Robinson, ARIES: background only; no decision rests on them alone.
- PostgreSQL pgstat crash behaviour (D7 reference): trained knowledge, file not re-read.
- The L1 file-space bound of the large path (D2): stated as a proof obligation of T11, not proven here.
- Provisional constants (Q, Qw, T, the 1 MiB WAL buffer, chunk sizes 1 024, re-registration every 64 leaves): chosen by the cited references where one exists (64 MB from PostgreSQL, 5 %/30/100 000 and 250 MiB from Neo4j defaults, 256 KiB ring and 200 ms from PostgreSQL), otherwise to be fixed by measurement.
- The expected WAL volume figures in D4 are arithmetic, not measurements.
