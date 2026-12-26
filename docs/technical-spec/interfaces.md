---
title: Interfaces
status: draft
last-reviewed: 2026-12-25
related:
  - architecture.md
  - bolt.md
  - ../functional-spec/application-abstractions.md
---

# Interfaces

## Public API shape

| Handle or item | Operations | Requirements |
|---|---|---|
| `Database` | `create(location, storage, memory_cap, owner, options)`, `open(location, storage, memory_cap, options)`, `close()` (10 s, `DEFAULT_CLOSE_TIMEOUT`) and `close_with_timeout(timeout)`, `session(principal, home_schema, home_graph)`, `register_procedure`, `register_write_procedure`, `register_function`, `routines`, `backup`, `restore`, `migrate` (on a closed location), `check_integrity` | FR-DB-001..009, FR-AUTH-002, FR-LIM-003, FR-API-005, FR-OPS-001..013, FR-REC-010 |
| `Session` | `execute(gql, parameters)`, `begin(options)` (isolation, access mode, limits, `tx_metadata`), `explain`, `profile`, `cancel`, `limits`, `set_limits`; `time_zone`, `set_time_zone`, `reset`, `reset_parameters`, `reset_schema`, `reset_graph`, `reset_time_zone`; `graph(path)`, `graph_path(value)`; `create_index`, `drop_index`, `create_constraint`, `drop_constraint`, `create_directory`; `list_transactions`, `terminate_transaction`; `import`, `export` (Sprint 4) | FR-API-001, FR-API-004, FR-API-007..009, FR-GQL-005, FR-OBS-003..006, FR-SES-001..004, FR-TX-004, FR-IMP-001..006 |
| `Transaction` | `execute`, `commit`, `rollback`, `cancel`, `create_directory`, `id`; algorithm runs (Sprint 5) | FR-TX-001, FR-API-009, FR-CAT-004, FR-CAT-005, FR-ALG-002 |
| `ResultStream` | `async fn next()` returning one row; `summary()` | FR-API-010 |
| `GraphTypeResolver` | `graph_type(principal, uri)`, implemented by the application | ABS-006 |
| `bolt::Server`, `bolt::Settings` (feature `bolt`) | `new(database, advertised_address, default_limits, authoriser)`, `with_settings(settings)`, `serve(connection)` | FR-BOLT-001, FR-BOLT-009, FR-LIM-004, ABS-001, ABS-002 |
| `bolt::Client` (feature `bolt`) | `connect(connection, auth)`, then auto-commit queries, transactions, `PULL`, bookmarks | FR-BOLT-002, FR-BOLT-019 |
| `Error` | GQLSTATUS code, message, cause; `record()`, its diagnostic record; `additional()`, the warnings raised before the failure | FR-BOLT-006 |

- `memory_cap` bounds the memory the crate accounts for. Outside it are only buffers whose size does not depend on the data, the operating-system cache, and spill files on RAM-backed file systems ([TS-08](storage.md#ts-08-buffer-pool-and-memory-cap) Outside the cap).
- Every operation that performs I/O or waits is `async` ([TS-02](architecture.md#ts-02-async-api-and-threading)).
- Operations that need a principal live on `Session` or `Transaction`, never on `Database`. Each of them is authorised and records an owner ([TS-23](#ts-23-authentication-and-authorisation)), and the catalog changes join a transaction (FR-CAT-004).
- The exception is `create`: its required `owner` argument is the principal recorded as the owner of the default schema and default graph ([TS-17](catalog-and-indexes.md#ts-17-catalog-and-statistics); user decision 2026-10-07). `create` makes no authorisation request ([TS-23](#ts-23-authentication-and-authorisation)).
- GQLSTATUS codes come from the ISO conditions insert ([S45]) where it defines one. Otherwise they are Neo4j's codes [S48], such as 25N11 and 50N05 ([TS-15](transactions-and-recovery.md#ts-15-serializable-isolation-and-write-locks)). Codes that depend on rules outside the inserts are provisional (OQ-005).
- **Built** (rmp #47 to #51, `src/api/`, `src/auth/`, `src/proc/`):
  - `Options` carries the authoriser (required), the metrics sink (optional; none discards the metrics) and `temp_dirs` (optional, set with `with_temp_dirs`; `src/api/database.rs:38-47, 64-67`): the ordered directories of spill files, which replace their detection; `create`, `open` and `restore` pass it to the engine ([TS-05](storage.md#ts-05-files-and-pages) Locations); and `graph_types` (optional, set with `with_graph_types`; [External graph types](#external-graph-types-abs-006)). Values are the public `Value` type; parameters are `Parameters`, a map from name to `Value` (IW006).
  - `Session` is a cheap clone; clones share its busy flag. Requests, `begin`, `commit`, `rollback`, `explain`, `profile` and the management calls take the flag; `cancel`, `list_transactions` and `terminate_transaction` do not, so they work while a request runs.
  - A request without result columns runs to its end inside `execute`. A request with columns runs one batch per pull; its auto-commit transaction commits when the last row is pulled, and is rolled back if the stream is dropped earlier.
  - Dropping a `Transaction` handle leaves the transaction active in its session (FR-GQL-005: text and API act on the same transaction); `SESSION CLOSE`, `ROLLBACK` or dropping the session ends it.
  - **Close** (FR-DB-008; rmp #413, #414, #419; `DbInner::close`, `src/api/database.rs`) has two phases.
    - *Grace*, up to the timeout: a session with an active transaction may run statements in it, commit it or roll it back, and the transaction list and termination work. New sessions, transactions, auto-commit statements and operations fail with 08N09. `close` goes on as soon as no transaction, operation or unlisted work is registered.
    - *Stop*: every request fails with 08N09. `close` stops what remains with the termination reason (25N14), all statuses first and the lock waiters once after, and waits until each has ended and released its engine handle, and until the clean-ups after drops have ended ([TS-02](architecture.md#ts-02-async-api-and-threading) Drops do not wait). A commit already under way completes; one that begins now either wins, and completes, or fails with 25N14 (`Txs::commit_tx`). Then the engine closes, so nothing commits after `close` returns.
    - The handle holds the engine's shared state only through its owning `Engine`, so the files close and `LOCK` is released at `close` while clones of the `Database` exist ([TS-27](storage.md#ts-27-single-process-lock)).
    - **Unlisted work.** `backup`, `check_integrity`, the look-ups of `session`, of the index and constraint drops and of `create_directory`, an auto-commit `explain`, and the part of a query-result export after its transaction has committed are registered too (`DbInner::begin_unlisted`), so that `close` awaits and stops them; the transaction list does not show them. A stopped integrity check ends at the next page it reads, in each of its parts: the page checks, the passes over the graphs, the degree entries and the indexes, the recount of the statistics and the data counts read through a store of the request (`Engine::request_store`), whose look-ups, scans and overflow walks ask the status before each page. A transaction's cursors read through it too (`src/tx/cursor.rs`).
    - Nothing the application still holds after `close` keeps the database's files open: a `ResultStream` keeps its rows, and its spill files are removed ([TS-05](storage.md#ts-05-files-and-pages) Locations).
    - An application procedure or authoriser that blocks its thread and never returns delays the stop phase: the crate cannot end a thread. An authoriser whose future does not complete does not.
  - **Operations** (rmp #391, #413). An import, a graph or database export, and an index or constraint creation run transactions of their own, so each is registered beside them (`DbInner::begin_operation`): the transaction list shows it with its principal and the name of the call as its current query, the session's time limit applies to it, and `cancel`, `terminate_transaction` and `close` stop it with 25N14. Its engine handle carries the request's status, which every transaction, sort and bulk build made through it checks. They do not count in the `transaction.` metrics. A database-scope import commits its catalog and then each graph, so a stop leaves what was committed before it. A stop that comes during such an intermediate commit takes effect after it (`Status::resume`, `src/tx/status.rs`).
    - **End of an export.** A stop ends an export, that of a query result included, until its files are written and synced; then it renames them, and `cancel` returns `false`. A query-result export keeps its session busy and its time limit until then.
  - `cancel` reaches the session's running request, auto-commit statements included (rmp #388), from the call of `execute` to the end of its stream.
  - **Index and constraint creation does not join the session's transaction** (deviation from the rmp #48 text, recorded there): each runs in a transaction of its own, as the online build and the constraint validation require ([TS-18](catalog-and-indexes.md#ts-18-indexes-and-constraints)). Index and constraint drops and directory creation join the active transaction when there is one, else commit their own (FR-CAT-004).
  - **Session state** (rmp #550, #551; `src/api/session.rs`). A session has a current schema, a current graph, a time zone (UTC when new) and parameters. `SESSION SET` and `SESSION RESET` change them, and so do the methods above. `reset` takes all of them back to a new session's.
    - A parameter of the request takes the place of a session parameter of the same name. The memory of session parameters is reserved in the cap. The nested statements of a procedure do not see them.
    - A session command changes the session at once: a `ROLLBACK` does not undo it.
  - **Access mode** (GT02; rmp #549). `TransactionOptions::access_mode` is `START TRANSACTION`'s `READ ONLY` or `READ WRITE`. A statement that writes in a read-only transaction fails with 25G03. Over Bolt the code is 08N03, below.
  - **`TypeSpec`** of a property type constraint is a property type, a list of one, or `Declared`, a type as GQL writes it, such as `STRING(20)`.
  - Index kinds (FR-IDX-001): single-property and range are one structure, a range index on one property; composite is a range index on two or more; lookup; point. Index and constraint definitions store no name and no owner: the listings name them `index_<id>` and `constraint_<id>`, and their authorisation object is their graph, with the graph's owner.
- **`ResultStream::summary()`**, available once the last row is pulled:
  - counters, as Neo4j's `SummaryCounters` (D-N4DRIVER): nodes created and deleted, edges created and deleted (Neo4j's relationships), properties set (a property that a statement removes counts as one; a `SET` of a whole record counts the properties it sets and those it drops; removing an absent property counts nothing), labels added and removed (an inserted node adds each of its distinct labels), catalog updates (Neo4j's `systemUpdates`, here the catalog objects a statement creates or drops), and whether any is above zero. There are no index or constraint counters: those change only through the API (FR-API-004);
  - the statement type, as Bolt's `type` (D-BOLTMSG): read, write, read-write or catalog;
  - the completion GQLSTATUS: 00000 for a result with rows, 02000 ("no data") for a result without rows, 00001 ("omitted result") for a statement with no result columns. All three are ISO conditions, and Neo4j uses the same three (D-N4STATUS, "Notifications"). The first warning takes the place of 00000 or 00001: 01004 (a `CAST` cut spaces or X'00'), 01G11 (an aggregate function skipped a null), 01G03 or 01G04 (`IF EXISTS` found no graph or graph type to drop);
  - `statuses`, the GQL-status objects (GA08; rmp #591; [Status objects](#status-objects)), the primary one first;
  - for PROFILE, the profiled plan ([TS-20](query-engine.md#ts-20-binder-planner-and-execution)).

### Status objects

A `StatusObject` is a condition, its standard description and a `DiagnosticRecord` (`src/gqlstatus/record.rs`; rmp #591). The order of the objects and the operation codes are lpg's own choice and **wait for the user's confirmation**.

- **Order**: exception, no data, warning, success, informational; one object per condition. Neo4j's result summary puts no data before a warning and a warning before success.
- **`CURRENT_SCHEMA`**: the path of the statement's `AT` clause, else of the session's current schema; `/` outside a request.
- **`position`**: the place in the text that the condition refers to, when there is one.
- **`OPERATION` and `OPERATION_CODE`**:

  | `OPERATION` | Code |
  |---|---|
  | empty: not known, as for a text with a syntax error | 0 |
  | `SESSION COMMAND` | 1 |
  | `TRANSACTION COMMAND` | 2 |
  | `CATALOG-MODIFYING STATEMENT` | 3 |
  | `DATA-MODIFYING STATEMENT` | 4 |
  | `QUERY STATEMENT` | 5 |

  `GQL.g4` places a lone `CALL` among the catalog-modifying statements; its operation is `QUERY STATEMENT`.

`GqlStatus::description` is the name of the condition, then of its subcondition: `data exception: division by zero`. It holds no value (IV016).

### GQLSTATUS codes

Each failure and its code (rmp task #39, point 5; rule above; D-N4STATUS). ISO lines are those of `ISO_IEC_39075(en)-conditions.xml`; Neo4j lines those of R-NEO `community/neo4j-gql-status/.../GqlStatusInfoCodes.java` @ `54a7dcf`, read for study only. A code that only matches Neo4j's description, with no Neo4j use of it for that case confirmed, is marked "by description".

| Failure (error kind) | GQLSTATUS | Source |
|---|---|---|
| Text `GQL.g4` does not accept | 42001, with the cause 42N45 where the text ends, else 42I06; both have the position | ISO (124); the causes are those that Neo4j 2026.09.0 sends (rmp #514): "unexpected end of input" (2395) and "invalid input" (1650) |
| A variable that is not defined | 42002, with the cause 42N62 | ISO (125); Neo4j (2493) |
| Two columns of one name | 42000, with the cause 42N38 and the position of the second name | ISO; Neo4j (2352) |
| A construct of an unsupported feature. All optional features are supported, so no text reaches it at present | 42001, with the cause 51N26 naming the feature code | Neo4j's helper for an unsupported construct builds exactly this pair (R-NEO `.../gqlstatus/GqlHelper.java:1234-1244`); provisional (OQ-005) |
| A name in a statement that resolves to nothing (in a catalog-modifying statement, see below) | 42002 | ISO (125) |
| A catalog-modifying statement that fails with 42N11, 42002 or G1000 | 42000, with that error as the cause | opengql/tck @ `d5f9e88` expects 42000 for each of these failures (`Create1.feature` [3], [5], [6]; `drop1.feature` [2], [4]–[6]); the pair follows the 42001 + 51N26 row; user decision 2026-10-11 (DECISION 386 on rmp #52) |
| A statement parameter that is not given | 42002, with the cause 42N81 | 42002: ISO (125); the cause is the one Neo4j 2026.09.0 sends, "missing request parameter" (2613), and tells the caller that the name is a parameter |
| A variable that a graph pattern binds as two element kinds (a node and an edge) | 42000, with the cause 22N27 | 42000 by DECISION 326 on rmp #43; the cause is Neo4j's for this case, which Neo4j raises as 22G03 with the cause 22N27 "invalid entity type" (697; R-NEO `community/cypher/front-end/ast/.../semantics/SemanticState.scala:545-575`, `SemanticError.scala:388-402`); user decision 2026-10-11 (DECISION 386 on rmp #52) |
| No such procedure; no such function | 42N08; 42N48 | Neo4j (2090; 2341) |
| A data exception (overflow, division by zero, invalid value type, string too long, …) | its ISO class-22 code, such as 22003, 22012, 22G03, 22001; 22012 has the cause 22N28, and 22G03 of an expression the cause 22N27 | ISO (70-111); the causes are those that Neo4j 2026.09.0 sends (717; 697) |
| `START TRANSACTION` while a transaction is active | 25G01 | ISO (114) |
| A statement that writes, or that changes the catalog, in a transaction started with `READ ONLY` or `AccessMode::ReadOnly`; over Bolt, the row on access mode `r` below | 25G03 | ISO (116); gql-compat @ `9de1991` `condition/25g03/write-in-a-read-only-transaction` |
| `COMMIT` or `ROLLBACK` with no active transaction | 2D000 | ISO class 2D (119) |
| A request on a closed session | 08000 | ISO class 08 (67) |
| `Serialization` | 25N11 | [TS-15](transactions-and-recovery.md#ts-15-serializable-isolation-and-write-locks) |
| `Deadlock` | 50N05 | [TS-15](transactions-and-recovery.md#ts-15-serializable-isolation-and-write-locks) |
| A request on a busy session (FR-SES-004) | 25N03 | Neo4j (1457) |
| A statement of a transaction that has ended, or a request through a `Transaction` that is no longer the session's active one | 25N05 | Neo4j "transaction closed" (1466), by description |
| A procedure call with too many arguments, or without one that has no default; a registration whose name is taken | 22N11 | Neo4j (601), by description |
| A `YIELD` of a column the procedure does not have | 42002 | ISO (125) |
| A `CALL` that is part of a larger statement, without `YIELD`, of a procedure with result columns | 42002, with the cause 42N25 | Neo4j: "`YIELD` is necessary if the procedure call is part of a larger Cypher statement" (Operations Manual, "Call procedures", `docs-operations` @ `0bb72f0` `modules/ROOT/pages/procedures/call-procedures.adoc:153`); Neo4j raises 42001 with the cause 42N25 "missing YIELD" (2224) and lets a procedure without result columns omit `YIELD` (R-NEO `community/cypher/front-end/frontend/.../phases/ResolvedCall.scala:163-178`; `.../gqlstatus/GqlHelper.java:1025-1034`). The top code is ISO 42002 (125), not 42001, because lpg's 42001 is text `GQL.g4` rejects or an unsupported feature; user decision 2026-10-11 (DECISION 386 on rmp #52) |
| A transaction cancelled (FR-API-009), terminated (FR-OBS-004) or timed out (FR-API-007) | 25N14, with the reason in the message | Neo4j: `Terminated` and `TransactionTimedOut` are client errors (R-NEO `community/common/.../exceptions/Status.java:151-154, 169`), and a client-error termination is 25N14 (`community/graphdb-api/.../TransactionTerminatedHelper.java:47-50`). Rolling it back succeeds ([TS-02](architecture.md#ts-02-async-api-and-threading)) |
| `Aborted`: a statement of a transaction an earlier failure aborted | 25N05 | Neo4j "transaction closed" (1466), by description. Rolling it back succeeds ([TS-02](architecture.md#ts-02-async-api-and-threading)) |
| `MemoryLimit` of the memory cap | 51N72 | Neo4j "memory pool out of memory" (3380) |
| The transaction memory limit (FR-API-007) | 51N73 | Neo4j "transaction memory limit reached" (3387) |
| No thread can be created for a request ([TS-02](architecture.md#ts-02-async-api-and-threading) Request threads) | 51N66 | Neo4j "resource exhaustion" (3347), by description; Neo4j reports the case as `Neo.TransientError.Request.NoThreadsAvailable` (Neo4j Status Codes) |
| A row or byte limit (FR-LIM-002) | 51N66 | Neo4j "resource exhaustion" (3347), by description: no reference has a result-size limit |
| A refusal of the authoriser (FR-AUTH-001) | 42NFF | Neo4j "permission/access denied" (2797) |
| A read-only routine that writes (FR-PROC-002) | 42N02 | Neo4j "writing in read access mode" (2052), by description |
| A closed graph type violated | G2000 | ISO class G2, "graph type violation" (147) |
| A definition of a graph type: an element type with implied labels and no key label; one with more than 63 key labels; an edge type without a key label; one with more than one (rmp #575) | 42012; 42013; 42014; 42015 | ISO class 42 |
| A conversion that fails ([TS-21](values-and-types.md#ts-21-values-and-types) Conversions) | 22018, 22007, 22G0H, 22G0B, 22G0C, 22G0V to 22G0Y, 22001 or 22G03, by the pair of types | ISO class 22 |
| A graph reference whose graph was dropped | 22G11 | ISO class 22 |
| `EdgesStillExist` | G1001 | ISO (143) |
| `EndpointDeleted` | G1002 | ISO (144) |
| `EndpointElsewhere`: an edge endpoint that the working graph lacks and another graph holds (element identifiers are engine-wide; rmp #208) | G1003 | ISO (145) |
| `GraphTypeInUse`, `NotEmpty` (in a catalog-modifying statement, the cause of 42000) | G1000 | ISO class G1, "dependent object error" (142) |
| `CatalogObjectExists`, `DatabaseExists` (in a catalog-modifying statement, the cause of 42000) | 42N11 | Neo4j "graph reference already exists" (2150), by description |
| `NotFound` through the API: a graph, schema, graph type or directory; an index; a constraint | 22N51; 22N69; 22N64 | Neo4j (839; 938; 911); by description for a schema, graph type or directory |
| `NoDatabase` | 22N51 | Neo4j "graph reference not found" (839), by description |
| `ConstraintViolation`: uniqueness or key; existence; property type | 22N79, with the cause 22N80; 22N77; 22N78 | Neo4j (1003, 1009; 979; 991) |
| `InvalidArgument` | 22N11 | Neo4j (601) |
| A Bolt message that is malformed or holds a value the endpoint does not accept ([TS-22](bolt.md#ts-22-bolt-and-packstream)) | 08N06, with a cause: 22G03, 22N00, 22N11, 22N54 or 22N56 | Neo4j (348; causes 501, 601, 852, 865), measured on `neo4j:2026.09.0` (rmp #509) |
| A value that the negotiated Bolt version cannot carry, before 6.0 (FR-BOLT-005) | 22N00 | Neo4j "unsupported value" (501), by description |
| A value to send that is over the bytes it may take in a Bolt message ([TS-22](bolt.md#ts-22-bolt-and-packstream)) | 22N56 | Neo4j "protocol message length limit overflow" (865), by description |
| A Bolt bookmark that is malformed or of another database; one of a commit that the database does not have | 08N12; 08N13 | Neo4j (369; 373), measured (rmp #509) |
| A Bolt message that the state does not accept; one with the wrong number of fields; a field with a value that is not allowed | 08N06, cause 08N10; 08N11, cause 22N57; 08N06, causes 08N06 and 22N03, 22N04, or 22N05 and 22004 | Neo4j (357; 365, 872; 524, 537), measured (rmp #514) |
| A Bolt field or message of the wrong type | 08N06 or 22G03, last cause 22N01 | Neo4j (505), measured (rmp #514) |
| A Bolt `db` that names no graph and no schema: in `BEGIN` or `RUN`; in `ROUTE` | 42001, cause 42N00; 22000, cause 22N51 | Neo4j (2106), measured (rmp #514) |
| A write over Bolt in a transaction of access mode `r` | 08N03, cause 42N02 | Neo4j (333), measured (rmp #514) |
| A GQL session or transaction statement in a Bolt `RUN` (FR-BOLT-016) | 42000, with the position of that statement | As the same statement inside a procedure |
| An open that fails: `Locked`, `LockMissing`, `MigrationRequired`, `NewerFormat`, `Corruption` found at open | 51N40 | Neo4j "unable to start database" (3196), by description |
| `Unusable`, `Corruption` found while open, any call after `close` | 08N09 | Neo4j "database unavailable" (352), by description |
| `CommitUnknown`: a commit that failed after its commit record began to be written ([TS-16](transactions-and-recovery.md#ts-16-commit-protocol) Unknown outcome; rmp #520) | 08007, with the failure as the cause (50N00 or 08N09) | ISO class 08, "transaction resolution unknown". Not ISO 40003, "statement completion unknown": it is of class 40, "transaction rollback", which says that the transaction was rolled back, and which JDBC makes a transient error (`SQLTransactionRollbackException`). CockroachDB sends 40003 (`pkg/sql/pgwire/pgerror/pgcode.go`). Neo4j's server sends 2DN05 or 2DN06, which are not of ISO and do not say that the outcome is unknown (R-NEO tag `2026.09.0` `community/kernel-api/.../TransactionFailureException.java:154-171`); its Python driver uses 08007 for a connection lost during a commit (`IncompleteCommit`, `neo4j-python-driver` @ `00b0ec4`, `src/neo4j/exceptions.py`) |
| `IncompleteBackup`, `LoadRunning`, `NotCleanlyClosed`, `MigrationPath` | 51N41 | Neo4j "admin operation failed" (3201-3205), by description |
| `Io`, `TreeDropped`, any other internal failure | 50N00 | Neo4j "internal error" (2812) |

#### ISO conditions

Every condition of `ISO_IEC_39075(en)-conditions.xml`, with a statement that raises it in lpg, or the rule that makes it unreachable (rmp #593). `src/test_support/conformance/conditions.rs` holds the table, runs each statement and compares this section with it; run its test `the_document_has_the_table` with `LPG_UPDATE_CONDITIONS=1` to write the lines below. `$n` is a parameter whose value is -1. A line whose code ends in `000` is the class without a subclass.

| Code | Condition | Raised by, or the rule that makes it unreachable |
|---|---|---|
| 00000 | successful completion | `RETURN 1 AS x` |
| 00001 | successful completion: omitted result | `INSERT (:P)` |
| 01000 | warning | Unreachable: lpg always raises a subclass, or a Neo4j code of the class |
| 01004 | warning: string data, right truncation | `RETURN CAST('abc   ' AS STRING(3)) AS x` |
| 01G03 | warning: graph does not exist | `DROP GRAPH IF EXISTS none` |
| 01G04 | warning: graph type does not exist | `DROP GRAPH TYPE IF EXISTS none` |
| 01G11 | warning: null value eliminated in set function | `INSERT (:P)`, then `MATCH (p:P) RETURN SUM(p.x) AS x` |
| 02000 | no data | `MATCH (p:None) RETURN p` |
| 03000 | informational | Unreachable: lpg has no informational condition |
| 08000 | connection exception | a request on a closed session |
| 08007 | connection exception: transaction resolution unknown | a commit whose record fails to reach stable storage |
| 22000 | data exception | `RETURN VALUE {FOR i IN [1, 2] RETURN i} AS x` |
| 22001 | data exception: string data, right truncation | `RETURN CAST('abcdef' AS STRING(3)) AS x` |
| 22003 | data exception: numeric value out of range | `RETURN CAST(1000 AS INT8) AS x` |
| 22004 | data exception: null value not allowed | `RETURN CAST(NULL AS INT NOT NULL) AS x` |
| 22007 | data exception: invalid date, time, or, datetime format | `RETURN DATE '2024-13-45' AS x` |
| 22008 | data exception: datetime field overflow | `RETURN DATE '9999-12-31' + DURATION 'P1D' AS x` |
| 22011 | data exception: substring error | `RETURN LEFT('abc', -1) AS x` |
| 22012 | data exception: division by zero | `RETURN 1 / 0 AS x` |
| 22015 | data exception: interval field overflow | `RETURN DURATION 'P1Y' * 1000000000000000000 AS x` |
| 22018 | data exception: invalid character value for cast | `RETURN CAST('a' AS INT) AS x` |
| 2201E | data exception: invalid argument for natural logarithm | `RETURN LN(0) AS x` |
| 2201F | data exception: invalid argument for power function | `RETURN POWER(0, -1) AS x` |
| 22027 | data exception: trim error | `RETURN TRIM(BOTH 'ab' FROM 'abcba') AS x` |
| 2202F | data exception: array data, right truncation | Unreachable: GQL has no array type: a list that is too long raises 22G0B |
| 22G02 | data exception: negative limit value | `MATCH (p) RETURN p LIMIT $n` |
| 22G03 | data exception: invalid value type | `RETURN CAST(1 AS DATE) AS x` |
| 22G04 | data exception: values not comparable | Unreachable: values that are not comparable compare as false or null (IV002) |
| 22G05 | data exception: invalid date, time, or datetime function field name | `RETURN DATE({"yer": 2024}) AS x` |
| 22G06 | data exception: invalid datetime function value | `RETURN DATE({"year": 2024, "month": 13, "day": 1}) AS x` |
| 22G07 | data exception: invalid duration function field name | `RETURN DURATION({"yeas": 1}) AS x` |
| 22G0B | data exception: list data, right truncation | `RETURN CAST([1, 2, 3] AS LIST<INT>[2]) AS x` |
| 22G0C | data exception: list element error | `RETURN CAST([1, 'a'] AS LIST<INT>) AS x` |
| 22G0F | data exception: invalid number of paths or groups | `MATCH SHORTEST 0 (a)-[:R]->{1,5}(b) RETURN a` |
| 22G0H | data exception: invalid duration format | `RETURN DURATION 'a' AS x` |
| 22G0M | data exception: multiple assignments to a graph element property | `INSERT (:P)`, then `MATCH (p:P) SET p.x = 1, p.x = 2` |
| 22G0N | data exception: number of node labels below supported minimum | Unreachable: a node may have no label |
| 22G0P | data exception: number of node labels exceeds supported maximum | Unreachable: the maximum is 2^32 - 1 (IL001), which the memory cap precedes (51N72) |
| 22G0Q | data exception: number of edge labels below supported minimum | Unreachable: the statement is refused before it runs, with 42006 |
| 22G0R | data exception: number of edge labels exceeds supported maximum | Unreachable: the statement is refused before it runs, with 42007 |
| 22G0S | data exception: number of node properties exceeds supported maximum | Unreachable: the maximum is 2^32 - 1 (IL001), which the memory cap precedes (51N72) |
| 22G0T | data exception: number of edge properties exceeds supported maximum | Unreachable: the maximum is 2^32 - 1 (IL001), which the memory cap precedes (51N72) |
| 22G0U | data exception: record fields do not match | `RETURN {a: 1} = {b: 1} AS x` |
| 22G0V | data exception: reference value, invalid base type | `INSERT (:P)`, then `MATCH (p:P) RETURN CAST(p AS ANY EDGE) AS x` |
| 22G0W | data exception: reference value, invalid constrained type | `INSERT (:P)`, then `MATCH (p:P) RETURN CAST(p AS NODE :Q) AS x` |
| 22G0X | data exception: record data, field unassignable | `RETURN CAST({a: 'x'} AS RECORD {a :: INT}) AS x` |
| 22G0Y | data exception: record data, field missing | `RETURN CAST({a: 1} AS RECORD {a :: INT, b :: INT}) AS x` |
| 22G0Z | data exception: malformed path | `INSERT (:P {i: 1})-[:R]->(:P {i: 2})-[:R]->(:P {i: 3})`, then `MATCH (a {i: 1})-[e]->(b)-[]->(c) RETURN PATH [b, e, c] AS x` |
| 22G10 | data exception: path data, right truncation | Unreachable: a path has no maximum length; the memory cap precedes any (51N72) |
| 22G11 | data exception: reference value, referent deleted | `INSERT (:P {x: 1})`, then `MATCH (p:P) DETACH DELETE p RETURN p.x AS x` |
| 22G12 | data exception: invalid value type | Unreachable: the insert gives 22G03 the same name, and lpg raises 22G03, as Neo4j does |
| 22G13 | data exception: invalid group variable value | `MATCH (a)-[e]->{2,3}(b) FILTER e.x = 1 RETURN a` |
| 22G14 | data exception: incompatible temporal instant unit groups | `RETURN DURATION_BETWEEN(DATE '2024-01-01', TIME '10:00:00') AS x` |
| 25000 | invalid transaction state | Unreachable: lpg always raises a subclass, or a Neo4j code of the class |
| 25G01 | invalid transaction state: active GQL-transaction | `START TRANSACTION`, then `START TRANSACTION` |
| 25G02 | invalid transaction state: catalog and data statement mixing not supported | Unreachable: a transaction may mix catalog and data statements (GP18) |
| 25G03 | invalid transaction state: read-only GQL-transaction | `START TRANSACTION READ ONLY`, then `INSERT (:P)` |
| 25G04 | invalid transaction state: accessing multiple graphs not supported | Unreachable: a transaction may use several graphs (GT03) |
| 2D000 | invalid transaction termination | `COMMIT` |
| 40000 | transaction rollback | Unreachable: a transaction that must be retried fails with Neo4j's 25N11 or 50N05 (TS-15) |
| 40003 | transaction rollback: statement completion unknown | Unreachable: a commit whose outcome is unknown fails with 08007 (TS-16) |
| 42000 | syntax error or access rule violation | `RETURN 1 AS a, 2 AS a` |
| 42001 | syntax error or access rule violation: invalid syntax | `RETURN` |
| 42002 | syntax error or access rule violation: invalid reference | `RETURN x` |
| 42004 | syntax error or access rule violation: use of visually confusable identifiers | Unreachable: identifiers are confusable only if they are equal (IW014) |
| 42006 | syntax error or access rule violation: number of edge labels below supported minimum | `INSERT (:P)-[]->(:P)` |
| 42007 | syntax error or access rule violation: number of edge labels exceeds supported maximum | `INSERT (:P)-[:A&B]->(:P)` |
| 42008 | syntax error or access rule violation: number of edge properties exceeds supported maximum | Unreachable: the maximum is 2^32 - 1 (IL001), which the memory cap precedes (51N72) |
| 42009 | syntax error or access rule violation: number of node labels below supported minimum | Unreachable: a node may have no label |
| 42010 | syntax error or access rule violation: number of node labels exceeds supported maximum | Unreachable: the maximum is 2^32 - 1 (IL001), which the memory cap precedes (51N72) |
| 42011 | syntax error or access rule violation: number of node properties exceeds supported maximum | Unreachable: the maximum is 2^32 - 1 (IL001), which the memory cap precedes (51N72) |
| 42012 | syntax error or access rule violation: number of node type key labels below supported minimum | `CREATE GRAPH TYPE t {(=> :A)}` |
| 42013 | syntax error or access rule violation: number of node type key labels exceeds supported maximum | a node type with 64 key labels |
| 42014 | syntax error or access rule violation: number of edge type key labels below supported minimum | `CREATE GRAPH TYPE t {(:A)-[=> :R]->(:A)}` |
| 42015 | syntax error or access rule violation: number of edge type key labels exceeds supported maximum | `CREATE GRAPH TYPE t {(:A)-[:R&S => :T]->(:A)}` |
| G1000 | dependent object error | `CREATE GRAPH TYPE t {(:A)} CREATE GRAPH g :: t`, then `DROP GRAPH TYPE t` |
| G1001 | dependent object error: edges still exist | `INSERT (:P)-[:R]->(:P)`, then `MATCH (p:P) NODETACH DELETE p` |
| G1002 | dependent object error: endpoint node is deleted | `INSERT (:P), (:Q)`, then `MATCH (a:P), (b:Q) DETACH DELETE a INSERT (a)-[:R]->(b)` |
| G1003 | dependent object error: endpoint node not in current working graph | `CREATE GRAPH g ANY`, then `USE g INSERT (:Q)`, then `INSERT (:P)`, then `MATCH (a:P) RETURN a NEXT USE g MATCH (b:Q) INSERT (a)-[:R]->(b)` |
| G2000 | graph type violation | `CREATE GRAPH g {(:A)}`, then `USE g INSERT (:B)` |

## TS-03 Storage abstraction

- **Decision**: a synchronous, dyn-compatible trait at file level, implemented by the application or by the crate's default.
  - Store operations: `open`, `create`, `remove`, `rename`, `rename_noreplace`, `list`, `create_dir`, `sync_dir`, `try_lock`, `available_space`, `allows_temp_locations` (below).
  - File operations: `read_at`, `write_at`, `sync_data`, `set_len`, `len`, `reserve(offset, len)`.
  - The default uses `std::fs` with `std::os::unix::fs::FileExt`, and `rustix` for `available_space` (`fstatvfs`), `reserve` (`fallocate`) and `rename_noreplace` (`renameat_with`). `std` offers none of the three.
  - **Modes** (rmp #393). `create` and `create_dir` of the default make files with mode `0600` and folders with mode `0700`, less the umask ([TS-05](storage.md#ts-05-files-and-pages) Modes). An implementation should keep other users out as well.
    - Neo4j states that "Only the operating system user that Neo4j runs as should have permissions to those files" (Operations Manual, "Security checklist", read 2026-12-22). PostgreSQL creates the files and folders of a cluster with `0600` and `0700` by default (`PG_FILE_MODE_OWNER`, `PG_DIR_MODE_OWNER`, R-PG @ `4aa1e5c` `src/include/common/file_perm.h:32, 38`).
    - Export files have the same mode, since they hold the same data. This is stricter than PostgreSQL, whose `COPY TO` leaves its files readable by others (`umask(S_IWGRP | S_IWOTH)`, R-PG @ `4aa1e5c` `src/backend/commands/copyto.c:1224`); the owner can change the mode of a finished export.
  - **Errors of `reserve`** (rmp #402). `StorageFull` (ENOSPC) and `QuotaExceeded` (EDQUOT) mean that no space is left and leave the database usable; the crate repeats a call that fails with `Interrupted` (EINTR); any other error sets the unusable latch.
  - **`rename_noreplace(from, to)`** (rmp #57 DECISIONs 464 and 476; `src/storage/mod.rs`, `src/storage/fs.rs`): renames atomically, and fails with `AlreadyExists` if `to` exists. Durable as `rename`, after `sync_dir`. Export files are committed with it ([TS-26](operations.md#ts-26-backup-restore-import-and-export) Export files).
    - The default implementation calls `renameat2` with `RENAME_NOREPLACE`. If the file system does not support the flag (`EINVAL`) or the kernel lacks the call (`ENOSYS`), it falls back, as tempfile 3.27.0 `persist` does, to `link`, which fails with `EEXIST` if `to` exists, then `unlink` of `from`; if the unlink fails, it removes `to` again before returning the error, so a failed call leaves no `to` (rmp #57 FINDING 472).
    - The trait's provided method fails with `Unsupported`: an implementation that cannot rename without replacing atomically must not pretend to.
  - **`create_dir(path)`** (design D12, [M-S8D](../evidence/sprint-8/03-storage-core-design.md)): creates one directory. If it exists, the call fails with `AlreadyExists`, which callers accept. Its only use is the database's `tmp/` folder ([TS-05](storage.md#ts-05-files-and-pages) Spill files), which `list` and `remove` then serve. The default calls `std::fs::create_dir`; the fault-injecting storage and the test storages implement it too.
  - **`allows_temp_locations()`** (rmp #251 DECISION 2289; `src/storage/mod.rs:247-266`): whether the crate may place this storage's spill files in temporary locations outside the database ([TS-05](storage.md#ts-05-files-and-pages) Locations). The provided method returns `false`: every spill file stays in `tmp/`, so an application storage decides alone (FR-LIM-008). `FsStorage` returns `true` (`src/storage/fs.rs:115-117`). A wrapper may forward the call to keep its inner storage's behaviour, as lpg-bench's counting storage does ([TS-30](quality-and-testing.md#ts-30-testing-and-conformance) Benchmark framework). A storage that returns `true` must accept absolute paths outside the location.
    - The crate creates each such spill file empty, mode `0600`, with `O_CREAT | O_EXCL | O_NOFOLLOW`, and closes it (`create_private`, `src/storage/spill/temp.rs:484-492`); every later open, read, write and removal goes through `Storage::open` and `Storage::remove` (`Tiers::create`, `open`, `remove`, `temp.rs:449-468`).
    - Done directly, not through the trait: creation of the private folder (`mkdirat`, mode `0700`), the `statvfs` space checks, the removal of earlier processes' leftover folders (`openat`, `fstat`, `unlinkat`; `temp.rs:498-563`), and `remove_dir` of this open's folders when the engine and its last spill file release them (`temp.rs:471-479`). None of them is database I/O.
  - Every other file the crate touches passes through the trait: `CONTROL`, `LOCK`, data, WAL, backup, restore, import, export, migration and spill files.
- **Satisfies**: ABS-003, FR-STO-002, NFR-VER-004, FR-REC-006, FR-REC-007, FR-DB-006, FR-OPS-011, FR-LIM-008.
- **Evidence**:
  - redb `StorageBackend` (`len`, `read`, `set_len`, `sync_data`, `write`, `close`; R-REDB `src/db.rs:74`).
  - turso `IO` and `File` traits (R-TURSO `core/io/mod.rs:153, 424`).
  - SQLite's crash-simulating VFS (R-SQLITE `src/test6.c`).
  - PostgreSQL reserves file space with `posix_fallocate` (R-PG `src/backend/storage/file/fd.c:2396-2425`).
  - `rustix::fs::fstatvfs` and `rustix::fs::fallocate` are safe functions (D-RUSTIX); `rustix::fs::renameat_with` with `RenameFlags::NOREPLACE` is in rustix 1.1.5 (`src/fs/at.rs:302`).
  - Linux man-pages 6.17, `rename(2)` (2026-02-08): `RENAME_NOREPLACE` "Don't overwrite newpath of the rename. Return an error if newpath already exists"; `EEXIST` if it exists; `EINVAL` "The filesystem does not support one of the flags in flags"; `renameat2()` since Linux 3.15; the flag is supported on ext4 since Linux 3.15, tmpfs since 3.17, XFS since 4.0. `link(2)` (2026-02-11): `EEXIST` "newpath already exists".
  - The `tempfile` crate commits without replacing the same way: `renameat2` with `RENAME_NOREPLACE`, else `link` and `unlink` (3.27.0 `persist_noclobber`, `src/file/imp/unix.rs:111-127`).
  - `create_dir`. `std::fs::create_dir` fails when "`path` already exists" (Rust 1.100.1 `library/std/src/fs.rs:3326`), and `EEXIST` maps to `ErrorKind::AlreadyExists` (`library/std/src/sys/io/error/unix.rs:150`). PostgreSQL creates its temporary-file directory on first use and ignores the error when it exists (R-PG @ `71e406c` `src/backend/storage/file/fd.c:1815-1828`).
- **Crates**: `rustix` 1.1.6 (feature `fs`; [TS-31](dependencies.md#ts-31-dependency-set)): dependency. `fs4` (which wraps `rustix` for `available_space`) and `nix`: not used.
- **Rejected**:
  - An async trait: the engine core is synchronous ([TS-02](architecture.md#ts-02-async-api-and-threading)).
  - Block-level or memory-mapped I/O: mmap needs `unsafe` ([TS-08](storage.md#ts-08-buffer-pool-and-memory-cap)).
  - Reserving space by writing zeros: twice the writes for every extent.
  - Checking that the target is absent, then `rename`: a target created in between is replaced (measured, rmp #57 FINDING 457).
  - `remove_dir`: `tmp/` is never removed; open empties it with `list` and `remove` ([TS-05](storage.md#ts-05-files-and-pages) Leftovers).
  - Recognising the default storage by downcasting `dyn Storage` (rmp #251 DECISIONs 2281, 2289): it needs a public supertrait change, and a wrapper could not keep the behaviour.
  - A sealed, crate-only method in place of `allows_temp_locations` (rmp #251 DECISION 2281, replaced by DECISION 2289): a wrapper could not forward it, so lpg-bench's counting storage kept every spill file in `tmp/` and could not measure the locations (rmp #251 FINDING 2287).

## Transport (ABS-001)

The transport abstraction is the bound `tokio::io::AsyncRead + AsyncWrite + Unpin + Send + 'static` on the connection the application passes to the Bolt endpoints. See [TS-22](bolt.md#ts-22-bolt-and-packstream).

## External graph types (ABS-006)

**Waits for the user's confirmation** (rmp #588). `CREATE GRAPH TYPE … AS COPY OF '<uri>'` (GH01) names a graph type outside the database, which the application gives through the trait `GraphTypeResolver` (`src/api/external.rs`).

- **Contract**: `graph_type(principal, uri)` returns, in a boxed future, the text of a graph type specification in braces, or `None`. `None`, or no resolver in `Options`, fails the statement with 42002; an error of the resolver fails it as it is.
- The crate opens no file and no connection. It reads the text with the limits of a statement and never runs it.
- The `uri` is what the principal wrote: the application checks it before it opens what it names.
- **When**: after the statement is authorised and before it takes a lock, also with `IF NOT EXISTS`. `EXPLAIN` does not ask. In an explicit transaction, the locks of earlier statements are held during the wait, which a stop or the time limit ends.
- **Satisfies**: ABS-006.

## TS-23 Authentication and authorisation

- **Decision**:
  - One dyn-compatible trait. Its methods return boxed futures (`Pin<Box<dyn Future<Output = …> + Send + '_>>`):
    - `authenticate(scheme, credentials)` → principal with optional home schema and home graph, or refusal;
    - `impersonate(principal, target)` → principal or refusal;
    - `authorise(principal, action, object, owner)` → allow or deny.
  - Actions use Neo4j's privilege names:
    - data actions: `TRAVERSE`, `READ`, `CREATE`, `DELETE`, `SET LABEL`, `REMOVE LABEL`, `SET PROPERTY`;
    - catalog actions: `CREATE` and `DROP` per kind (directory, schema, graph type, graph);
    - `CREATE INDEX`, `DROP INDEX`, `SHOW INDEX`, `CREATE CONSTRAINT`, `DROP CONSTRAINT`, `SHOW CONSTRAINT`;
    - `SHOW TRANSACTION`, `TERMINATE TRANSACTION`;
    - `EXECUTE PROCEDURE`, `EXECUTE FUNCTION`.
  - The object of a data action is its graph. The owner is the one recorded on the catalog object ([TS-17](catalog-and-indexes.md#ts-17-catalog-and-statistics)).
  - After planning and before execution, the crate asks once per statement for every `(action, object)` pair the plan can perform. API operations ask once per call, except `create`, which runs before any session or principal exists and makes no request ([TS-17](catalog-and-indexes.md#ts-17-catalog-and-statistics) Creation). A refusal fails the request before any effect. Consequence: a statement fails if its plan could perform a refused action, even when the data would not have led it to.
  - Rust API sessions receive their principal from the application and are not authenticated.
  - **Built** (rmp #48, #380, #381, #394, #428, #429, #431; `src/auth/mod.rs`). `authenticate` and `impersonate` have default implementations that refuse: only the Bolt server endpoint calls them, in the form that [TS-22](bolt.md#ts-22-bolt-and-packstream) (Credentials, Impersonation) states. Each distinct request, action, object and owner, is asked once per statement. The owner counts because a database that holds a catalog name with a `/`, which can no longer be created ([TS-17](catalog-and-indexes.md#ts-17-catalog-and-statistics)), can hold two objects of one path. A refusal (42NFF) fails the statement and aborts its transaction. Nested statements of a procedure are authorised the same way when they run, from the statement's blocking thread (`Handle::block_on`). `requests` collects the pairs with a `match` over the plan operators and over the items of `SET` and `REMOVE` that has no wildcard arm: a new operator does not compile until it states what it asks.

    | The plan can | Asks | On |
    |---|---|---|
    | scan, seek or expand a graph | `TRAVERSE`, `READ` | the graph |
    | read a property, label or endpoint of an element, in any expression | `READ` | each graph the element can be in |
    | insert | `CREATE` | the graph |
    | set or remove a property | `SET PROPERTY` | the graph |
    | set a label; remove a label | `SET LABEL`; `REMOVE LABEL` | the graph |
    | delete, with or without `DETACH` | `DELETE` | the graph |
    | create a catalog object | `CREATE` of its kind | its path; the owner is its parent's, or the principal when the same statement list creates the parent |
    | drop a catalog object | `DROP` of its kind | its path; the owner is its own |
    | `CREATE OR REPLACE` a graph or graph type that exists | `DROP` and `CREATE` of its kind | its path |
    | take the content of a graph type: `COPY OF`, or `CREATE GRAPH` with the type's name | `TRAVERSE`, `READ` | the type's path; the owner is its own, or the principal when the same statement list creates the type. For the inline type of a graph, also the graph's path, with the graph's owner |
    | call a procedure of the application, an algorithm or a point search | `EXECUTE PROCEDURE` | the routine's registered name, with an empty owner |
    | call a function of the application, of `gds.similarity` or of `gds.linkprediction` | `EXECUTE FUNCTION` | the routine's registered name, with an empty owner |
    | call an algorithm, a point search or a link-prediction function | `TRAVERSE`, `READ`, and the write actions of a write mode | the working graph |
    | call `show_indexes`; `show_constraints` | `SHOW INDEX`; `SHOW CONSTRAINT` | every graph |

  - **Elements that no scan gives.** A node or an edge can reach an expression from a parameter, at any depth of its value, or from a procedure, and an expression reads it from whichever graph of the statement holds it. `Origins` computes, for each slot of the plan, the graphs its elements can be in: the graph of the scan, expansion or insert that gives them, and every graph of the statement for a parameter that holds an element and for a procedure's columns, unless the procedure is a built-in that never returns an element (`RoutineRef::yields_elements`): `point`, `point.distance`, `show_indexes`, `show_constraints`, `show_catalog`, `gds.similarity.*` and `gds.linkprediction.*`. `show_transactions` can return one, in the `tx_metadata` of a transaction. The rule needs the parameter values, so that `FOR r IN $rows INSERT (:P {v: r.v})` over records without elements asks `CREATE` alone. A query-result export writes the contents of the elements it returns, so it also asks `TRAVERSE` and `READ` on the graph of each, once per graph, before it writes them; a refusal, like any other failure of the export, aborts the transaction of its request, the session's active one included ([TS-26](operations.md#ts-26-backup-restore-import-and-export)). The operands of a chain of set operators use the same slots ([TS-20](query-engine.md#ts-20-binder-planner-and-execution), Composite queries), so `Origins` keeps the graphs of a slot per operand (`Nodes`): the variable of one operand adds no request to those of another (rmp #608).
  - **Routines.** The execute actions follow Neo4j ([S65] of the functional specification). Nothing is asked to execute `point` and `point.distance`, which are built-in functions there, nor the `show_*` procedures, which are its `SHOW` commands. A built-in routine declares the actions on data it performs; a routine of the application declares none, because it reaches data only through nested GQL. Its other effects are outside the crate's knowledge: the execute action is what guards them.
  - **Graph types that a statement reads** (rmp #431; `type_read`, `type_requests`). These statements take the content of an existing type: `CREATE GRAPH TYPE ... COPY OF` and `CREATE GRAPH ... TYPED` with a name. `LIKE` (GG04) and `CREATE GRAPH ... AS COPY OF` (GG05) read a graph: `TRAVERSE` and `READ` are asked on it, and for `LIKE` on its named graph type too (`graph_read`, `graph_requests`; rmp #582). Neither function has a wildcard arm, so a new form does not compile until it states what it reads. An external graph type (GH01) asks nothing beyond the creation: the resolver gets the principal and decides. The inline type of a graph can be named, as `$graph type of g`, so the graph is asked about too: an application knows the type by its graph. A type that does not exist asks nothing, and the statement fails with the code of its absence.
  - **Message of a violated closed type** (rmp #431; `violation`, `src/query/exec/write.rs`). The labels and property names of the element are in the message of G2000 only if `READ` on its graph is allowed. This is the one request that a statement makes after it has started: it is asked when the violation is found, also if the plan asked `READ` already, and its answer changes the message and nothing else. A failure to get the answer, such as a stop, counts as a refusal. `SET`, `REMOVE` and an edge to a node that exists need a `MATCH`, which asks `READ` before the statement starts; only an `INSERT` of new elements reaches the violation without it. A bulk import does not ask it: every element it names comes from the file that the principal gave.
  - **Graphs as values** (rmp #583, #590). A statement that works in the graph of a parameter or of a variable asks what the same statement asks for a graph by name. A graph given to a procedure is asked `READ` once per graph and execution, before the call; `EXPLAIN` asks it for the graphs known from the plan. The nested statements that the procedure runs on the graph are authorised as the caller's.
  - **`IF EXISTS` and `IF NOT EXISTS`** change no request, so a principal that may not create or drop an object does not learn whether it exists.
  - **Objects that the statement itself creates** (GP18; rmp #543; `owners`, `Creator`). An object that a statement reads after a catalog-modifying statement of the same program can be the one the program made, owned by the principal, or the one that was there before it, owned by somebody else: `IF NOT EXISTS` keeps an existing object, and a statement in the body of a `CALL` may not run. A procedure that the statement calls can also create the object, as the principal. The request is therefore made for both owners, also when no object is there yet. Only an object that an earlier statement of the same list creates without `IF NOT EXISTS` is asked about with the principal alone.
  - **Catalog listing.** `show_catalog` asks `TRAVERSE` on each object's path and leaves out what is refused; a refusal does not fail it. Each object is asked about on its own, so an allowed graph in a refused schema is listed, as a statement on it runs. The type of a graph with an inline type is left out with its graph, because its name holds the graph's. The column `definition` holds the normal form of a graph type ([TS-21](values-and-types.md#ts-21-values-and-types), IV003), as in `CREATE GRAPH TYPE t {…}`, and NULL for other objects (rmp #575).
  - **EXPLAIN** asks what running the statement asks before it starts, from the same plan and before any of the plan is returned: a plan holds names and estimates taken from the statistics. What the nested statements of a procedure would ask is not known, since the procedure does not run.
  - **Transactions.** `SHOW TRANSACTION` and `TERMINATE TRANSACTION` name a transaction object, whose owner is the transaction's principal, and are asked only for another principal's transaction.
  - **The database handle** is an administrative capability (user decision 2026-12-22, rmp #395). `backup`, `restore`, `migrate`, `check_integrity`, `close`, `register_procedure`, `register_write_procedure`, `register_function`, `routines` and `session` ask nothing: they have no principal, and whoever holds the handle can open a session of any principal.
  - **Refused and missing objects** give different codes (user decision 2026-12-22, rmp #395): 42NFF for a refusal; 42002, 22N51 or 22N11 for an object that does not exist. Names are resolved before the authoriser is asked, so a principal can learn that a name it may not access exists.
- **Satisfies**: ABS-002, FR-AUTH-001 to FR-AUTH-005, BR-AUTH-001, FR-API-004, FR-SES-001, FR-SES-002, FR-BOLT-011, FR-BOLT-012, FR-BOLT-013, FR-OBS-003, FR-OBS-004.
- **Evidence**: Neo4j read, write and database privilege names (D-PRIV, [S46]); R-PG @ `REL_18_0`: `src/backend/parser/parse_utilcmd.c:1168` (`SELECT` on the table that `LIKE` copies) and `src/backend/executor/execMain.c:2380` (an error message leaves out the columns that the user may not `SELECT` and did not write); `async fn` in traits is not object-safe (D-AFIT).
- **Crates**: `async-trait` is not used; the boxed futures give the same dyn compatibility without a dependency.
- **Rejected**:
  - A check per element during execution (Neo4j's fine-grained model): the object of a data action here is a graph, so the plan and the parameter values determine every check.
  - A synchronous trait: an application check may need I/O.
  - `READ` on every graph of every statement that has an expression: an insert from plain parameters would need `READ`.
  - `SHOW CONSTRAINT` for the graph type that a statement reads, which is what Neo4j asks to show a graph type (Cypher Manual, "Show graph types", <https://neo4j.com/docs/cypher-manual/current/schema/graph-types/list-graph-types/>, read 2026-12-23): there the type belongs to one database; here it is a catalog object of its own, which `TRAVERSE` already lists.
  - `READ` before each write to a graph of a closed type, for the message alone: a principal allowed only to write could no longer do so.
  - One code for a refused and a missing object: the user kept them apart (rmp #395).
  - `EXPLAIN` that checks before it plans: the pairs come from the plan, and execution asks at the same point.

## TS-24 Procedures, functions, metrics and events

- **Decision**:
  - **Procedures and functions.**
    - Each database handle keeps a registry of signatures: name, parameters with defaults, result columns, and mode `ReadOnly` or `ReadWrite`. Functions add a result type. Nothing is persisted.
    - Implementations are synchronous and return row iterators. They run on the statement's thread with a context that gives the caller's snapshot, the cancellation status and the memory tracker.
    - Read-only is enforced in three ways: the read-only context type has no write methods; the binder rejects a `ReadWrite` procedure where only reads are allowed; and nested GQL run through a read-only context fails if it modifies data.
    - Rows a procedure returns are charged to the memory cap. Memory it allocates on its own is not.
  - **Names and calls** (provisional, OQ-005).
    - A `CALL` names its routine with `procedureReference`: an optional parent and a name, or a reference parameter (`GQL.g4:1458-1465`). No GQL statement creates a procedure, so no catalog object is one.
    - A database handle's registry holds the built-in and the application's routines in one namespace. A reference whose parent is object names only, such as `gds.pageRank.stream`, is looked up by its whole dotted text. A `$$` parameter gives the text of a reference, which is read as if the statement had it ([TS-20](query-engine.md#ts-20-binder-planner-and-execution)). A reference with a schema part names no registered routine and fails with 42N08.
    - `GQL.g4` has no function call in value expressions (`valueExpressionPrimary`, `GQL.g4:2220-2235`). A registered function is therefore called with `CALL` (FR-API-006): it is a routine with exactly one result column, declared when it is registered, that returns exactly one row.
    - The binder checks a routine's mode wherever the call stands: the oracle parses a lone `CALL` as a catalog-modifying statement ([TS-19](query-engine.md#ts-19-parser) Ambiguities).
  - **Built-in procedures.**
    - The four catalog-listing procedures `show_transactions`, `show_indexes`, `show_constraints` and `show_catalog`.
    - The algorithm procedures, registered under the names, parameters, modes and output columns that FR-ALG-007 and the inventory table fix (for example `gds.pageRank.stream`, `gds.pageRank.write`; [TS-25](algorithms.md#ts-25-graph-algorithms)).
    - **Point procedures** (user decision 2026-10-08, "Valores + CALL", OQ-006; [TS-21](values-and-types.md#ts-21-values-and-types)). Mode `ReadOnly`. Arguments are positional, not one record as Neo4j's `{x: 1, y: 2}`. `INTEGER` arguments are accepted for `FLOAT` parameters (IA005).

      | Call | Yields | Semantics |
      |---|---|---|
      | `point(x :: FLOAT, y :: FLOAT, z :: FLOAT = NULL, srid :: INTEGER = NULL)` | one row: `point` | A point. With `srid` null: SRID 7203, or 9157 when `z` is given. With `srid` 4326 or 4979: `x` is the longitude, `y` the latitude, `z` the height. `z` must be given exactly when the SRID is 9157 or 4979, and any other SRID fails; both fail with 22N11, as does a coordinate or a latitude that [TS-21](values-and-types.md#ts-21-values-and-types) Coordinates refuses. If `x` or `y` is null, `point` is null. |
      | `point.distance(from :: POINT, to :: POINT)` | one row: `distance` (`FLOAT`) | The distance of TS-21 Spatial: metres for WGS-84, coordinate units for Cartesian. Null if either point is null or their CRSs differ. |
      | `point.nodesWithinDistance(label :: STRING, property :: STRING, center :: POINT, distance :: FLOAT)` | one row per node: `node`, `distance` | Every node of the working graph that has `label` and whose `property` is a point in `center`'s CRS at a distance of at most `distance` from it. Rows have no order. No rows when `center` or `distance` is null. |
      | `point.edgesWithinDistance(edgeType :: STRING, property :: STRING, center :: POINT, distance :: FLOAT)` | one row per edge: `edge`, `distance` | The same for edges of `edgeType`. |

      - **Index.** The two searches use the ONLINE point index on `(label or edge type, property)` when one exists (`Transaction::within_chunk`, `src/index/mod.rs`; [TS-18](catalog-and-indexes.md#ts-18-indexes-and-constraints)). Otherwise they scan the label or edge type with the same filter, so the rows are the same with and without the index (FR-TYPE-005).
      - **Memory** (rmp #415). A search keeps its matches, 16 bytes each, until their rows are read, and charges them before it holds them; the call fails with 51N72 or 51N73 when they do not fit. It checks the status as it reads.
      - Not specified: `point.withinBBox` and point equality, which Neo4j's point index also serves. No requirement needs them.
    - **Rows in memory** (FR-LIM-006, rmp #415). Every built-in returns one row, charges the rows it keeps, or spools them. A test over the registry names which for each one, so a new built-in cannot be added without it (`every_built_in_routine_bounds_the_memory_of_its_rows`, `src/proc/tests.rs`). The listings charge each row; what the catalog returns at once (the children of one object, the definitions of one graph) and the rows of `show_transactions` are charged once they are read.
    - The validity of these names as GQL procedure references is provisional (OQ-005).
  - **Built** (rmp #50, `src/proc/`; registry layout ported from zu @ `a821319` `crates/zu-query/src/procedures.rs`, Apache-2.0).
    - A routine is registered with a `Signature` (name, parameters with optional defaults, result columns) and an implementation whose type is its mode: `ReadProcedure` and `Function` read only, `WriteProcedure` may write. `ReadContext` offers `query` (nested read-only GQL in the caller's transaction and snapshot), `check` (the status, 25N14 once stopped), `reserve` (charges bytes of the routine's own memory until the rows of the call end: their iterator returns its last row or an error, or is dropped; the iterator itself cannot reserve, so a call charges only what it reserved before it returned) and `principal`; `WriteContext` adds `execute`. A nested statement that would modify data fails with 42N02 before it runs; transaction and session commands fail with 25G01, 2D000 or 42000.
    - The binder resolves `CALL` by the whole dotted name; a schema part fails with 42N08. In a query (a statement ending in `RETURN`) a read-write routine fails with 42N02. Arguments fill the parameters in order, then their defaults. A lone `CALL`, which the parser reads as a catalog-modifying statement, returns its yielded columns, as Neo4j's standalone `CALL` does; without `YIELD` every result column becomes a variable of its name. A `CALL` that is part of a larger statement needs `YIELD` when the routine has result columns, else it fails with 42002 and the cause 42N25, as Neo4j requires ("GQLSTATUS codes" above). `OPTIONAL CALL` gives one row with nulls in the yielded columns for a row that the routine gives none.
    - **Table and graph parameters** (GP14, GP15; rmp #590; `src/proc/argument.rs`). `Parameter::table(name, columns)` takes a binding table, with these columns and types when any are given; `Parameter::graph(name)` takes a graph; `or_null()` makes a parameter optional. A parameter without a kind takes neither: an argument of the wrong kind fails with 22N11 and the cause 22G03. `ReadContext::rows` reads a table, one row at a time; `ReadContext::query_on` and `WriteContext::execute_on` run a statement in a graph. No default can hold a graph or a table.
    - The operator `ProcedureCall` calls the routine once per input row and pulls its rows a batch at a time. The values it yields are charged as built for the batch ([TS-20](query-engine.md#ts-20-binder-planner-and-execution), Rows in flight), so a batch of large values ends early and their charge lasts as long as a batch shares them (FR-LIM-006, rmp #415). PROFILE's peak memory of the operator is the most bytes that the rows of one batch and the routine's own reservations took together.
    - The built-in listings use Neo4j's values: index types `RANGE`, `LOOKUP`, `POINT`; constraint types `NODE_PROPERTY_UNIQUENESS`, `NODE_PROPERTY_EXISTENCE`, `NODE_PROPERTY_TYPE`, `NODE_KEY` and their `RELATIONSHIP_` forms; property types written as `STRING | LIST<STRING NOT NULL>` (Cypher Manual "List indexes", "List constraints", read 2026-10-11). `populationPercent` is 100.0 for an ONLINE index and null while it is POPULATING (the build records no progress). `transactionId` is `transaction-<id>`, Neo4j's `<database>-transaction-<id>` without a database name; `status` is `Running` or `Terminated with reason: …`; `startTime` is a UTC zoned date-time; `elapsedTime` a `DURATION(DAY TO SECOND)`; `metaData` a record.
  - **Metrics built** (rmp #51): the query execution metrics when a request ends (success with its latency in milliseconds, or failure); `index.<kind>.queried` once per run of an index scan or seek (`lookup` for a label scan, `point`, `range` for a range seek, `single_property` or `composite` for an equality seek on a one- or many-property index) and `index.<kind>.populated` when a build makes an index ONLINE (`lookup`, `point`, `range` for one property, `composite`). The data count gauges are set by `Database::check_integrity`, which counts every node and edge of every graph: the statistics hold no total count ([TS-17](catalog-and-indexes.md#ts-17-catalog-and-statistics)). `transaction.started`, `transaction.committed` and `transaction.rollbacks` are counted by the API (`DbInner::begin_tx`, `Txs::end_tx`, `src/api/database.rs`), so they count user transactions only. `transaction.committed` counts every committed user transaction, read-only ones included, as Neo4j's `transaction.committed` (the sum of `committed_read` and `committed_write`) and Memgraph's `memgraph_committed_transactions_total` do; the internal commits of tokens, index builds and bulk installs are not counted (rmp #151). `Session::create_index` and `Session::import` start no API transaction and count in none of the three. `transaction.commit_latency` is recorded by `Txs::end_tx` with `transaction.committed`: one sample per committed user transaction, read-only ones included, the duration of its storage commit call, so its sample count equals `transaction.committed` and internal commits do not enter its percentiles (rmp #153). `transaction.failed_commits` is recorded per storage commit that returned an error, internal ones included. A user transaction whose commit has an unknown outcome (08007; [TS-16](transactions-and-recovery.md#ts-16-commit-protocol) Unknown outcome) is counted there, and neither in `transaction.committed` nor in `transaction.rollbacks` (rmp #520). One whose commit panicked is in none of the three; the panic is an event of `lpg::background`.
  - **Events built** (rmp #51): the request span records `transaction_id` and `tx_metadata` once the transaction is chosen; `peak_memory_bytes` is the most the transaction held from the accountant when one of the statement's operators reserved, or at a batch boundary; `buffer_hits` and `buffer_misses` are the statement's own reads. The blocking part of a request runs with the caller's `tracing` dispatcher, so its events reach the caller's subscriber.
  - **Metrics.** An own sink trait per database handle with `counter`, `gauge` and `histogram` calls and static metric names, grouped by the categories of FR-OBS-001. Names of the Sprint 3 categories, Neo4j's without its `<prefix>.`:
    - query execution: `db.query.execution.success` and `db.query.execution.failure` (counters), `db.query.execution.latency.millis` (histogram of successful executions, in milliseconds);
    - query execution, plan cache (Sprint 10, rmp #220): `query.plan_cache.hits` and `query.plan_cache.misses` (counters, lpg names): one per statement that looked up the plan cache, a hit when a compiled plan was reused ([TS-20](query-engine.md#ts-20-binder-planner-and-execution) Plan cache);
    - data counts: `neo4j.count.node`, `neo4j.count.relationship` and `neo4j.count.relationship_types` (gauges; the last is the number of edge-type tokens);
    - indexes: `index.<kind>.queried` and `index.<kind>.populated` (counters), with `<kind>` `lookup`, `range` or `point` as in Neo4j, and `single_property` or `composite` for the two kinds Neo4j does not have (lpg names).
    - store size (Sprint 8, rmp #74): `store.spill_bytes` (counter, in bytes, lpg name): the length of each spill file, added when the file is removed ([TS-05](storage.md#ts-05-files-and-pages) Spill files), in the `store.` group of the store-size gauges (`src/obs/mod.rs`).
    - oldest snapshot (rmp #426): `transaction.oldest_snapshot_age` and `transaction.versions_kept` (gauges, lpg names; [Space held by open transactions](operations.md#space-held-by-open-transactions)).
    - cache reuse (Sprint 10, rmp #197): `page_cache.evicted_unused`, `page_cache.evicted_reused` and `page_cache.rereads_same_statement` (counters, lpg names), in the `page_cache.` group of `page_cache.hits`, `page_cache.page_faults`, `page_cache.evictions` and `page_cache.flushes`: each eviction adds 1 to `evicted_reused` if its page served a hit of a statement other than the one that loaded it, or a hit outside any statement, and to `evicted_unused` otherwise, so their sum is `page_cache.evictions`. `rereads_same_statement` counts the hits served to the statement that loaded the page before any other statement's hit. The two eviction counters are sent as the eviction happens, as `page_cache.evictions` is; `rereads_same_statement` is sent with `page_cache.hits` ([TS-08](storage.md#ts-08-buffer-pool-and-memory-cap) Reuse accounting). `page_cache.ring_reuses` (counter, lpg name; rmp #229) counts the reuses of a bulk read's ring slots, which are not evictions and are counted in none of the eviction counters ([TS-08](storage.md#ts-08-buffer-pool-and-memory-cap) Ring for bulk scans).
    - algorithms (Sprint 10, rmp #196): `algorithm.projection.duration` and `algorithm.compute.duration` (histograms, in nanoseconds, lpg names), `algorithm.projection.peak_bytes` and `algorithm.compute.peak_bytes` (histograms, in bytes, lpg names): one sample of each per algorithm run that completes the phase, from a `CALL`, the Rust API or the `bench` feature's steps. A phase's peak is the most bytes the transaction held during the phase above what it held when the phase started ([TS-25](algorithms.md#ts-25-graph-algorithms) Phases).
    - background failures (rmp #420): `check_point.failures`, one per failed checkpoint of the checkpointer thread, and `transaction.gc_failures`, one per failed garbage-collection pass or refresh of an index's distinct count (counters, lpg names).
    - A call of the sink must not panic. A panic on a thread of the engine, or on the thread of the time limits, makes the database unusable; on a request's thread it fails the request with 50N00, or with 08007 if it was told of a stored commit ([TS-02](architecture.md#ts-02-async-api-and-threading) Failure of a background thread). `begin` calls the sink on its caller's thread, which then has the panic.
    - A call of the sink must not block (rmp #409): it runs on the thread that does the work, which may be the one that drops a stream or a session. `page_cache.accounted_bytes` is sent by one thread at a time; a change made during another thread's call is sent by that thread after it, so no thread waits for another's call, intermediate totals may be left out, and the last total is always sent (`MemoryAccountant::publish`, `src/storage/memory.rs`).
  - **Events.** `tracing` events per request carry the query text and `tx_metadata`, never parameter values.
    - Target `lpg::query`: one span per request, with fields `query`, `tx_metadata`, `principal`, `transaction_id`. Events at `INFO`: `start`; `success` with `elapsed_ms`, `peak_memory_bytes`, `buffer_hits`, `buffer_misses`; `fail` with `gqlstatus` and `message`.
    - Target `lpg::transaction`: events at `INFO` for `start`, `commit`, `rollback` and `commit_unknown` (a commit with an unknown outcome, 08007), with `transaction_id`, `principal` and `tx_metadata`.
    - Target `lpg::background` (rmp #420): events at `ERROR` when a background thread panics or its work fails, with `thread` (its name), `unusable` (whether the database is now unusable) and `panic` or `error`; an index build adds `index`. Those of the engine's threads and of `lpg-request-time` go to the process's global subscriber: no caller's dispatcher reaches these threads. That of a request's thread goes to the subscriber of the request's caller.
    - No field, message or `Debug` output holds a parameter value. Error messages are built without values (IV016, [TS-20](query-engine.md#ts-20-binder-planner-and-execution)).
- **Satisfies**: ABS-004, ABS-005, FR-API-005, FR-API-006, FR-PROC-001..004, FR-LIM-006, FR-ALG-002, FR-ALG-007, FR-OBS-001, FR-OBS-002, FR-OPS-005, FR-OPS-006, FR-BOLT-018.
- **Evidence**:
  - Neo4j checks procedure modes at run time (`procedure-api/.../Mode.java`, `kernel/.../ProcedureCaller.java`; R-NEO).
  - Memgraph passes an immutable graph to read procedures (R-MG `src/query/procedure/mg_procedure_impl.cpp`; line references in [M-QE](../evidence/research/research-03-query-engine.md) §Q8).
  - The `metrics` crate supports one process-global recorder, or a thread-scoped one inside a closure (D-METRICS).
  - Point procedures. Neo4j's `point(input)` builds a point from a map whose `x`, `y` without `crs` or `srid` default to Cartesian 7203 (9157 with `z`), or with `srid` 4326 or 4979 read as longitude and latitude; `point.distance(from, to)` returns a `FLOAT`, null for a null argument or for points in different CRSs (Cypher Manual, "Spatial functions", checked 2026-10-08). Memgraph has the same `point(map)` and `point.distance(x, y)` (Memgraph documentation, "Functions", checked 2026-10-08). Neo4j's point index solves `point.distance(n.prop, center) <= distance` (Cypher Manual, "Create indexes", point indexes, "Supported predicates"). Neither reference has a search procedure: they write the search as a predicate, which needs a function call GQL lacks; the search procedures' names are lpg's.
  - Names: no GQL statement creates a procedure, so a named call waits "on a name the standard never supplies" (R-GQLC README, on GP04, GP14 and GP15).
  - Metric names: Neo4j Operations Manual, "Metrics reference", tables of query execution, data count and index metrics (checked 2026-10-08).
  - Events: Neo4j logs query events `start`, `fail` and `success`, and transaction events `start`, `commit` and `rollback`, at `INFO`, with the query text, the executing user, `annotationData` (the transaction metadata), the elapsed time, page hits and faults and the error's GQLSTATUS; parameters only when parameter logging is on (Neo4j Operations Manual, "Logging", query log fields, checked 2026-10-08). FR-OBS-002 removes the parameters.
- **Crates**: `tracing` is a dependency. `metrics` is not used: it has no recorder per database handle.
- **Rejected**:
  - Run-time-only write checks: the types remove the check from the hot path.
  - Async procedures: they run on the blocking statement thread.
