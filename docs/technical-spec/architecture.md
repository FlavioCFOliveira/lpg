---
title: Architecture
status: draft
last-reviewed: 2026-12-10
related:
  - README.md
  - interfaces.md
  - storage.md
  - transactions-and-recovery.md
  - query-engine.md
---

# Architecture

## Overview

`lpg` is one Rust library crate that the application links into its process ([scope](../functional-spec/scope.md)). It has no server, no sockets and no global state shared between database handles other than the process-wide worker pool ([TS-25](algorithms.md#ts-25-graph-algorithms) Worker pool), which holds no database state. Each open database is an independent engine instance with its own files, threads and memory cap.

## Components

| Component | Responsibility | Specified in |
|---|---|---|
| API | Database, session, transaction and result handles; async boundary | [TS-02](#ts-02-async-api-and-threading), [interfaces.md](interfaces.md) |
| GQL front end | Lexer, parser, binder, planner | [query-engine.md](query-engine.md) |
| Executor | Pull-based batch operators, limits, cancellation, EXPLAIN and PROFILE | [TS-20](query-engine.md#ts-20-binder-planner-and-execution) |
| Transactions | MVCC, read-set validation, lock table, commit | [transactions-and-recovery.md](transactions-and-recovery.md) |
| Catalog and indexes | Catalog tree, tokens, statistics, indexes, constraints | [catalog-and-indexes.md](catalog-and-indexes.md) |
| Storage | Storage trait, page file, buffer pool, B+trees, graph layout | [storage.md](storage.md) |
| Durability | WAL, checkpoint, recovery | [transactions-and-recovery.md](transactions-and-recovery.md) |
| Values | Runtime values, encodings, temporal and spatial types | [values-and-types.md](values-and-types.md) |
| Procedures | Registry, built-in procedures, application procedures | [TS-24](interfaces.md#ts-24-procedures-functions-metrics-and-events) |
| Algorithms | Snapshot projection, algorithm library | [algorithms.md](algorithms.md) |
| Operations | Backup, restore, import, export, migration | [operations.md](operations.md) |
| Bolt (feature `bolt`) | Server and client endpoints, PackStream | [bolt.md](bolt.md) |

A request flows: API or Bolt → parser → binder → planner → authorisation ([TS-23](interfaces.md#ts-23-authentication-and-authorisation)) → executor → transactions → storage. A commit flows: validation → apply → WAL group → publish ([TS-16](transactions-and-recovery.md#ts-16-commit-protocol)).

## TS-01 Crate layout

- **Decision**: one crate `lpg` with `#![forbid(unsafe_code)]` at its root. The Bolt endpoints are compiled only with the Cargo feature `bolt`, which is off by default. Internal modules: `api` (the handles `Database`, `Session`, `Transaction`, `ResultStream`), `auth` ([TS-23](interfaces.md#ts-23-authentication-and-authorisation)), `query` (lexer, parser, AST, binder, planner and executor: [query-engine.md](query-engine.md)), `tx`, `storage`, `catalog`, `index`, `types`, `proc`, `algo`, `ops`, `obs`, `bolt`. The algorithm library is always compiled. The test-only parser oracle is a separate, unpublished crate in the same repository ([TS-30](quality-and-testing.md#ts-30-testing-and-conformance)).
- **Satisfies**: FR-API-003, NFR-REL-002, NFR-SAFE-001, FR-ALG-005, NFR-VER-002.
- **Evidence**: redb, fjall and neo4rs each publish one crate (R-REDB, R-FJALL, R-NEO4RS). Module `query`: Grafeo keeps its binder, planner, optimizer and executor in one `query` module (R-GRAFEO @ `3c23dbe` `crates/grafeo-engine/src/query/`) and zu its query layer in `zu-query` (R-ZU `crates/zu-query`); the executor is not GQL-specific, so the module is not named `gql`. Sessions live in `api` with the other handles (rmp task #47). Renamed on 2026-10-08 from `gql` and `session`; no code used either name.
- **Rejected**: several published crates (engine, Bolt, algorithms): NFR-REL-002 names one crate and no requirement needs a split.

## TS-02 Async API and threading

- **Decision**:
  - The engine core is synchronous. The public API is `async` and runs on the application's tokio runtime.
  - Statement work runs on the crate's own request threads: each pull of a result batch moves the statement's cursor to one of them, fills one batch and returns ([TS-20](query-engine.md#ts-20-binder-planner-and-execution)). No thread is held while the caller does not pull.
  - **Request threads** (rmp #410; `src/api/threads.rs`). A pool of the crate's own `std::thread`s, one pool per process, used for nothing else. A request is handed to a free thread, or to a new one created with it.
    - **How many.** One for each request at work: a request that runs, or that waits for a lock, for a commit's group or for the authoriser. A query-result export uses two. The pool has no bound of its own, and an idle thread ends after 10 s. The number of requests the application makes at once is therefore the number of threads. The crate uses no blocking thread of the application's runtime, so `max_blocking_threads` may be 1.
    - **Stack.** Each has a stack of 64 MiB (`REQUEST_STACK`, `src/query/plan/mod.rs`; rmp #382), which holds the deepest plan ([TS-20](query-engine.md#ts-20-binder-planner-and-execution) Plan depth). It is address space: the kernel commits only the pages a thread touches, which stay with the thread until it ends, and it never backs a thread's stack with huge pages (`MAP_STACK` sets `VM_NOHUGEPAGE`, Linux 6.12 `include/linux/mman.h`). Two settings of the host change this: with `vm.overcommit_memory=2` the whole stack of each request thread counts against the commit limit, and `mlockall(MCL_FUTURE)` commits it.
    - **Memory.** A statement that waits keeps the memory it has reserved, usually 128 KiB for an operator that buffers rows (`CHUNK`, `src/query/exec/mod.rs`). When the memory cap has no room for one more, that statement fails with 51N72 and does not wait.
    - **Why no bound.** A request that waits for a lock ends only through another request, the commit or rollback of the lock's holder. With a bound, the waiters can take every thread, and the holder's request then waits behind them for ever.
    - **When threads run out.** If the operating system refuses a new thread (`EAGAIN`: the limit of threads of the user, the cgroup or the kernel), the request fails at once with 51N66, and the next batch of a stream does too, which aborts its transaction. A request never waits behind those at work, since they may all wait for the lock whose holder's commit it is. `cancel`, `list_transactions` and `terminate_transaction` need no request thread.
    - **A thread is free before its caller has the result.** Under the pool's mutex it takes its next job or counts itself idle, and only then sends the reply, so a caller that makes one call at a time is not refused for want of the thread that served it (rmp #410).
    - **Reserved threads.** Commit, rollback and `close` end the waits of the others. When no request thread is to be had, commits, rollbacks and the clean-ups after a drop queue for the thread `lpg-request-end`, and one `close` at a time runs on `lpg-request-close`. A request thread that ends its job takes from that queue too. Only a request that is nothing but `COMMIT` or `ROLLBACK`, comments and white space aside, has this right (`only_ends_transaction`, `src/query/lexer/mod.rs`): one with a statement before it could wait for a lock on the thread that the commit of the lock's holder needs. Creating, opening or restoring a database creates both first and fails with 51N66 if it cannot. A `close` that finds its thread closing another database fails with 51N66 and leaves the database open.
    - **The application's runtime.** The request's thread enters the runtime the request was made from, if there is one, so the authoriser's futures may use its timers and its I/O. The crate itself needs no runtime and no time driver. Dropping that runtime drops its pending requests, which cancels them (Dropped futures, below), and waits for none of them.
  - **Time limits** (rmp #408; `Times`, `src/api/threads.rs`). One thread per process, `lpg-request-time`, holds the deadlines of the open transactions and operations. At a deadline it stops the status, which ends every wait of the request, and aborts the transaction in place if no statement of it runs. It is created with the reserved threads. It sleeps until the first deadline, and a new one wakes it only if it is earlier. It holds the registry of a database's transactions (`Txs`, `src/api/database.rs`), never the database, so it cannot be the one that closes it.
  - Each database handle owns four `std::thread`s: the WAL writer ([TS-09](transactions-and-recovery.md#ts-09-wal-and-group-commit)), the checkpointer ([TS-11](transactions-and-recovery.md#ts-11-checkpoint)), the garbage collector ([TS-14](transactions-and-recovery.md#ts-14-mvcc)) and the buffer cleaner `lpg-cleaner` ([TS-08](storage.md#ts-08-buffer-pool-and-memory-cap)). It also owns one `lpg-index-build` thread per running index build, started by the index creation call and, at open, for every POPULATING index ([TS-18](catalog-and-indexes.md#ts-18-indexes-and-constraints)). Closing the handle stops them after a final checkpoint; dropping it stops them without one, which recovery treats as a crash (FR-DB-009). Both stop the WAL writer last, after the other threads have ended, so a group that a checkpoint waits for, or that a last internal batch joins, is still written (rmp #88). A build stopped by close or drop resumes at the next open.
  - **Failure of a background thread** (rmp #420). No background thread ends unnoticed.
    - A panic, one of the application's `MetricsSink` included, is caught at the top of a thread of the engine (`guard_thread`, `src/storage/engine.rs`). It sets the unusable latch ([TS-12](storage.md#ts-12-checksums-corruption-and-integrity-check)) and emits an error event ([TS-24](interfaces.md#ts-24-procedures-functions-metrics-and-events) Events): the current and later operations fail with 08N09 until the database is reopened. The thread is not restarted, since what it shared may be half changed.
    - The request threads and the reserved ones, `lpg-request-end` and `lpg-request-close`, belong to no database. A panic there is caught around the job (`src/api/threads.rs`): it emits the event with `unusable=false`, the caller's future fails with 50N00, or with 08007 if it was a commit that may be stored ([TS-16](transactions-and-recovery.md#ts-16-commit-protocol) Unknown outcome), the job's transaction ends, and the thread goes on. If a `close` panics, every transaction still ends, and the engine then stops as after a drop without `close`: the files are closed and the next open recovers. A clean-up after a drop has no caller, so its panic is only reported.
    - A panic of `lpg-request-time` while it ends a transaction emits the event with `unusable=true` and makes that transaction's database unusable. The thread goes on, since it serves the limits of the other databases too.
    - An error is reported as an event of the same target. The thread goes on when the database is still usable: a failed checkpoint is tried again at the next trigger and a failed garbage-collection pass at the next pass, and each is counted (`check_point.failures`, `transaction.gc_failures`); a failed index build is started again by the next open.
  - Algorithm runs, projection builds and bulk-import sorts run their parallel work as tasks of one process-wide worker pool ([TS-25](algorithms.md#ts-25-graph-algorithms) Worker pool).
  - Handles: `Database`, `Session`, `Transaction`, `ResultStream` with `async fn next()`. The API shape is in [interfaces.md](interfaces.md#public-api-shape).
  - `Database` is a cheap clone of one shared engine. `close` acts on the engine, and afterwards every clone fails. "Dropped without close" (FR-DB-009) means that the last clone was dropped while the engine was open.
  - A session holds an atomic "busy" flag. A request that arrives while another runs fails with a GQLSTATUS error (FR-SES-004).
  - **Owned transactions.** The work of a request thread is a `'static` closure, so a transaction and its cursor own what they use. A transaction holds an `Engine` handle made by `Engine::handle(Arc<Core>)` instead of `&Engine`, and its snapshot registrations are detached slots of the registry, which `Transaction::end` withdraws (`Readers::enter_detached`, `Readers::leave`, `src/storage/freelist.rs`; rmp #47). No self-referential crate is used.
  - **Built** (rmp #47, #407 to #410, `src/api/`). Each request and each result batch runs in one call on a request thread. It takes the kernel transaction out of the shared record (`Txs::checkout`, `src/api/database.rs`) and a guard gives it back (`InUse`); the cursor moves into the closure and back. The record's mutex is held for a few instructions, never while a statement runs. When the guard gives the transaction back:
    - after a panic, it aborts and ends the transaction, so a panic in a procedure, the planner or an operator leaves no lock, snapshot or registered transaction (rmp #407). The statement fails with 50N00; an explicit transaction is then refused with 25N05 until its session rolls it back;
    - if the transaction was abandoned meanwhile, it aborts and ends it;
    - if it was stopped meanwhile, it aborts it in place, which frees its locks, snapshot and memory.
  - **Drops do not wait** (rmp #409). Dropping a stream, a session, a transaction handle or a future returns without waiting for a statement, for the application's code or for a large clean-up.
    - If a statement holds the transaction, the drop stops the statement; its thread ends the transaction when it gives it back.
    - An idle transaction that holds no temporary file and at most 64 KiB of writes, locks and reads (`Transaction::ends_quickly`; a chosen bound, not a measured one) is rolled back by the drop itself. A larger one, and every cursor, whose size and depth cannot be told, go to a thread of the crate (`Txs::clear_up`), whose stack also holds rows nested too deep for the caller's (rmp #411).
    - What is handed over stays registered until it has ended, so `close` waits for it. It holds no reference to the database, so it is never the database's last holder.
    - The session's next request waits for the clean-up instead of failing with 25N03: its caller has not made two requests at once.
    - The locks a drop takes are held for a few instructions and never while the metrics sink, the `tracing` subscriber or the authoriser runs.
    - The drop of the last handle of a database that was not closed does wait: for the clean-ups and for the engine's threads, so that the location can be opened again when it returns. The rustdoc of `Database` and `Session` says so and points to `close`.
  - **Dropped futures** (rmp #390, #425). The effect of dropping the future of a call before it completes is stated in the rustdoc of each public `async fn`:
    - `execute`, `next`, `explain`, `profile`, `import`, `export`, `create_index`, `create_constraint`, the drops and `create_directory` are cancelled, as `Session::cancel` does, unless their commit has begun, which then completes;
    - `commit`, `rollback`, `backup`, `close`, `check_integrity`, `create`, `open`, `restore` and `migrate`, once polled, go on to their end;
    - the session stays busy (25N03) until the work of the abandoned call has stopped or ended; after the drop of a stream whose pull was not running, the next request waits instead (Drops do not wait, above);
    - after a dropped `next`, the next call of `next` returns how the statement ended: 25N14 if it was cancelled, `None` with the summary if its auto-commit commit succeeded, or its error.
    - A call that takes values wraps them before it makes its future (`Given`, `src/types/limits.rs`), so a future that is never polled drops values of any depth without recursion (rmp #411).
  - A statement's status check reads one atomic per transaction ([TS-20](query-engine.md#ts-20-binder-planner-and-execution) Limits and cancellation). Time limits, above, sets it at the deadline.
  - Session and transaction statements in GQL text, and the matching API calls, reach the same session and transaction functions (FR-GQL-005):
    - A session has at most one active transaction, begun by `START TRANSACTION` or by `Session::begin`; text and API act on the same one.
    - `START TRANSACTION`, or `begin`, while a transaction is active fails with 25G01 and leaves that transaction as it was.
    - `COMMIT` or `ROLLBACK` with no active transaction fails with 2D000.
    - A request that is nothing but `ROLLBACK`, comments and white space aside, succeeds when its transaction was cancelled, terminated or timed out, before the request or while it runs, or aborted by an earlier failure, as `Transaction::rollback` does (user decision 2026-12-22, rmp #434; `only_rolls_back`, `src/api/session.rs`). `COMMIT`, and a request with a statement before its `ROLLBACK`, end the transaction, store nothing and fail with 25N14 after a stop and 25N05 after a failure; so does a `ROLLBACK` with a comment of an unsupported feature (GB02, GB03). A closed or unusable database refuses both forms with 08N09. Two cases of 25N05 stay errors: a request through a `Transaction` that is no longer the session's active one, and a transaction whose commit has begun (`fails_as_aborted`).
    - `SESSION CLOSE`, or dropping the `Session`, rolls back the active transaction and ends the session. A later request on it fails with 08000.
- **Satisfies**: NFR-PLAT-003, FR-API-001, FR-API-002, FR-API-010, FR-DB-002, FR-DB-008, FR-DB-009, FR-GQL-005, FR-SES-004, NFR-PERF-007.
- **Evidence**:
  - tokio states that a running `spawn_blocking` task cannot be aborted and recommends a separate executor or a limit for many CPU-bound jobs (D-TOKIO). Memgraph pulls rows through synchronous cursors (R-MG `src/query/plan/operator.hpp:102-131`), and Neo4j's community runtime is a pull, row-at-a-time iterator model (Cypher Manual, "Runtimes: concepts"; [M-QE](../evidence/research/research-03-query-engine.md) §Q4.1). Measured on the reference hardware (M-QE §Q4.2): one `spawn_blocking` hand-off costs 13.9 µs; a thread with a channel costs 13.8 µs per item; at 1 024 rows per batch the hand-off costs about 14 ns per row.
  - Turso's Rust binding keeps an `Arc` of its connection (R-TURSO @ `8cc059b` `bindings/rust/src/connection.rs:57`) and its `Rows` own their `Statement` (`bindings/rust/src/rows.rs:8-11`).
  - Codes: the ISO conditions insert has 25G01 "active GQL-transaction" (line 114), class 2D "invalid transaction termination" (119) and class 08 "connection exception" (67). zu raises 25G01 for a start inside a transaction and 2D000 for an end without one, rolls back on `SESSION CLOSE` and refuses later statements with 08000 (R-ZU `crates/zu/src/session.rs:1030-1051, 1104-1115, 1005-1017`). Neo4j has no GQL transaction statements: its conformance page notes that Cypher has no `START TRANSACTION`, `COMMIT` or `ROLLBACK` (Cypher Manual, "Supported optional GQL features", GD01). For a stopped transaction, its kernel's `rollback` returns normally and only `commit` reports the termination (Neo4j @ `60ecacb`, `community/kernel/src/main/java/org/neo4j/kernel/impl/api/KernelTransactionImplementation.java:1221-1231, 1327-1332`).
- **Crates**: tokio is a dependency ([TS-31](dependencies.md#ts-31-dependency-set)). `futures` (for a `Stream` trait) is not used: `next()` follows neo4rs `RowStream::next` (R-NEO4RS).
- **Rejected**:
  - The blocking pool of a tokio runtime of the crate's own: when the operating system refuses a thread and the pool has at least one, `spawn_blocking` queues the task and reports success, so the holder's commit can wait for ever behind its waiters; with no thread it panics (`spawn_task`, tokio 1.54.2 `src/runtime/blocking/pool.rs`).
  - The time limit as a tokio timer of the caller's runtime: it does not run without a time driver, nor once that runtime is dropped. A deadline that each statement checks, with timed waits for locks: it does not end an idle transaction, whose locks and snapshot the limit must free.
  - The blocking pool of the application's runtime, used until rmp #410: with n threads, n sessions that wait for a lock stopped the holder's commit, and one query-result export stopped with one thread. tokio describes `spawn_blocking` as intended for bounded work and notes that long tasks reduce the pool's capacity (tokio 1.54.2 `src/task/blocking.rs:120-131`).
  - Bounding the statements that may wait at once: the holder's own next statement, or its commit, can be the one refused, and the crate cannot read the size of the application's pool.
  - Ending a statement that must wait for a lock and running it again when the lock is granted, with no thread held: the operators keep their state on the stack of the call that locks, so the statement would have to restart, with its effects undone.
  - A thread for each session for as long as it is open: sqlx-sqlite (`sqlx-sqlite/src/connection/worker.rs:108-115`) and tokio-rusqlite (`src/lib.rs:390`) have a thread per connection, and PostgreSQL a process (R-PG @ `71e406c` `src/backend/postmaster/launch_backend.c:205-222`). The pool gives the same guarantee and holds no thread for an idle session.
  - An async engine throughout: page misses are blocking `pread` calls ([TS-08](storage.md#ts-08-buffer-pool-and-memory-cap)).
  - A dedicated thread per open result: same hand-off cost, and it holds a thread while a Bolt client is idle.
  - `tokio::task::block_in_place`: it panics on a `current_thread` runtime (tokio documentation, quoted in M-QE §Q4.1), which the application may use.
