# Changelog

All notable changes to `lpg` are recorded in this file. The format follows [Keep a Changelog 1.1.0](https://keepachangelog.com/en/1.1.0/), and the project follows [Semantic Versioning 2.0.0](https://semver.org/spec/v2.0.0.html). Versions 0.x are unstable: the API and the on-disk format may change between them.

## [Unreleased]

### Added

- **Bolt endpoints**, behind the cargo feature `bolt`, which is off by default. They speak Bolt 5.0 to 5.4, 5.6 to 5.8, 6.0 and 6.1, and carry GQL only. The application opens or accepts the connections and does the TLS. The documentation of the module `bolt` lists the differences from Neo4j that a driver can see.
  - `bolt::Server` serves a `Database` to Neo4j drivers. The official drivers for Python, Go, Java, JavaScript and .NET are tested with it.
  - `bolt::Client` runs statements and transactions on a Bolt server.
- `Authoriser::authenticate`, which only the Bolt server calls: it receives a scheme and credentials, and returns a principal or a refusal.

### Changed

- A commit that fails after its record began to be written fails with 08007, "transaction resolution unknown", and the failure as its cause: the transaction may be stored, so check it before running it again. Before, it failed with 50N00 or 08N09, as a commit that stored nothing. A panic of the application's metrics sink or `tracing` subscriber after a commit also gives 08007, not 50N00.
- Errors carry the causes that Neo4j sends: 42N45 or 42I06 for a syntax error, 42N62 for an undefined variable, 42N38 for a repeated column name, 42N81 for a missing parameter, 22N27 for a wrong type, 22N28 for a division by zero and 22N80 for a repeated unique value. The GQLSTATUS of the errors is the same as before.

### Fixed

- A statement returns the rows that come before a row that fails, and then the error. Before, those rows were lost, and a `LIMIT` that did not need the failing row failed too.
- A row that `OFFSET` or `LIMIT` leaves out can no longer fail the statement through an expression of `RETURN`.
- A node that the pattern excludes can no longer fail the statement through a predicate inside a quantified step.
- A duration plus or minus a duration, or times an integer, fails with 22015 only when the result is out of range. Before, `DURATION 'PT1.5S' * 9007199254740992` failed.
- A restored database has an identity of its own. Before, it shared that of its source, so files of the two could be exchanged without an error at open. If a crash interrupts the first open of a restored database, do not open it with version 0.1.0 afterwards.
- The time zones `localtime` and `posixrules`, whose rules depend on the host, are refused as unknown zones. A value already stored with one keeps its name and offset.

## [0.1.0] - 2026-12-24

The first release. This entry describes what the version contains. The [release notes](docs/releases/0.1.0.md) hold a minimal program, the guarantees and their limits, and how the version was verified.

The Bolt protocol endpoints are not part of this version.

### Added

#### Rust API

- `Database`: create, open, close, restore and migrate a database location; back it up while it is open; check its integrity. One process may hold several databases open. A location that is already open is refused with 51N40, the code of every refused open. `close` waits 10 s by default for running transactions, then stops them.
- `Session` and `Transaction`: asynchronous calls on the application's tokio runtime. A session runs auto-commit requests and explicit transactions, one request at a time; a second request is refused with 25N03.
- `ResultStream`: rows are read one at a time; the summary holds counters and the GQLSTATUS. `Session::profile` and `Session::explain` give the plan, measured and estimated.
- Query parameters, cancellation of a running request, and the list and termination of transactions.
- Optional limits per session or transaction, none of them set by default: time (25N14), memory (51N73), and rows and bytes of each statement's result (51N66).
- `Error` with a GQLSTATUS code, a message, a position in the text and a cause.

#### GQL

- The mandatory surface of GQL (ISO/IEC 39075:2024), as the opengql/grammar project's `GQL.g4` defines it, and 44 of the 228 optional features. [`docs/supported-features.md`](docs/supported-features.md) lists them; the list is provisional. A request that uses another feature fails with 42001, whose cause 51N26 names the feature.
- Reading: `MATCH` and `OPTIONAL MATCH`, `WHERE`, `FILTER`, `LET`, `FOR`, `RETURN` with `DISTINCT`, `ORDER BY`, `OFFSET` and `LIMIT`, `NEXT`, `USE`, and `EXISTS` and `VALUE` subqueries.
- Path patterns: label expressions with `&`, `|` and `!`, quantified edges and paths, bounded and unbounded, path variables, and the selectors `ALL`, `ANY`, `ANY SHORTEST`, `ALL SHORTEST`, `SHORTEST k` and `SHORTEST k GROUPS`.
- Writing: `INSERT`, `SET`, `REMOVE` and `DELETE`, with `DETACH` and `NODETACH`, on properties and labels.
- Catalog: schemas, graphs and graph types, open or closed. Catalog and data statements may share one transaction, but not one statement block with `NEXT`. The Rust API creates directories (`create_directory`). A session starts in the schema `/public` and the graph `/public/lpg`, with the time zone UTC.
- Transactions: `START TRANSACTION`, `COMMIT` and `ROLLBACK`.
- Aggregates: `COUNT`, `SUM`, `AVG`, `MIN`, `MAX`, `STDDEV_SAMP`, `STDDEV_POP` and `COLLECT_LIST`. The items of `RETURN` without an aggregate are the grouping key.
- Functions on character strings, lists, paths, dates, times and durations.
- `CALL` of the built-in routines `show_catalog`, `show_indexes`, `show_constraints`, `show_transactions`, `point`, `point.distance`, `point.nodesWithinDistance` and `point.edgesWithinDistance`, of the graph algorithms, and of the application's own procedures and functions.

#### Values

- INT64, FLOAT64, booleans, character strings, byte strings, dates, local and zoned times and date-times, durations, points, lists, records, paths, and node and edge references.
- A property holds any of the scalar values, or a list whose elements have one type and are not null.
- Time zone rules come from the operating system's zone database.

#### Graph algorithms

- 97 algorithms, called with `CALL` or `Session::run_algorithm`: paths, centrality, communities, components, similarity, link prediction, spanning trees, flow, matching, colouring, cycles, routing and isomorphism. The documentation of `Session::run_algorithm` lists them with their routines.
- They carry the names, parameters and columns of Neo4j Graph Data Science where it has the algorithm, and otherwise those of Memgraph MAGE or derived names.
- 38 of them run in parallel. `concurrency` and `readConcurrency` are 4 by default, and the result is the same at every value.
- A routine with the name of a Neo4j Graph Data Science procedure takes one configuration record and no graph name. The record is given as a query parameter, since record literals are not supported. The modes are `stream` and `write`. Where the result depends on a random choice or on an order, it may differ from that of Graph Data Science.
- The input is the graph, filtered by labels and edge types, as the caller's transaction sees it. There are no named projections.
- PageRank, label propagation and the local clustering coefficient take `semantics: 'GRAPHALYTICS'`, which gives the results that LDBC Graphalytics defines. The default is `'GDS'`.

#### Indexes and constraints

- Range indexes on one or several properties, lookup indexes on labels and edge types, and point indexes, created through the Rust API and built while writes go on. Each graph starts with one lookup index for labels and one for edge types. `create_index` returns before the index is built; queries use the index once it is online, which `show_indexes` reports. An index or a constraint is created in a transaction of its own, and has a number, not a name.
- Queries use range and lookup indexes on nodes only. A range index on edges is accepted and maintained, but no query reads it. A point index on edges serves `point.edgesWithinDistance`.
- Uniqueness, property existence, property type and node key constraints.

#### Storage and transactions

- A storage engine of its own, with pages of 8 KiB, a write-ahead log with group commit and full-page images, and a CRC-32C checksum on every page.
- ACID transactions with multiversion concurrency control. Isolation is serializable by default; snapshot isolation is chosen per transaction through the Rust API. Reads do not wait for writes.
- A memory cap per database, a required argument with no default. Sorts, aggregations, the writes of a transaction and old versions may exceed it: they go to temporary storage or stay on disk. A list built by `COLLECT_LIST` must fit in memory.
- `Options::temp_dirs` names the directories of temporary files. By default `lpg` uses RAM-backed file systems first, then the disk.
- `Storage`, the trait through which all input and output passes, with the implementation `FsStorage`.

#### Operations

- Full online backup, and restore into an empty location. A backup is refused with 51N41 while a fast load runs or waits.
- Import and export in CSV, JSON Lines, GraphML and a native dump. An import runs as one transaction or, into an empty graph, as a parallel fast load. Invalid records abort the import by default, or are skipped and written to a report.
- A whole database is exported and imported as a native dump only, and imported only into a database that holds nothing else. The result of a query is exported in the other three formats. An export never replaces a file, and each import names a report file that must not exist yet. The GraphML import refuses content that `lpg` cannot store, such as undirected edges.
- On-disk format version 4. `Database::migrate` takes a cleanly closed database of version 3 to it. Only development builds wrote version 3.
- Metrics through `MetricsSink`, and `tracing` events, which carry the text of a query and never the values of its parameters.

#### Authorisation

- The `Authoriser` trait, implemented by the application, is asked about each action of a session on data, the catalog, indexes, constraints, transactions and routines before it takes effect. A refusal fails with 42NFF; `show_catalog` and the list of transactions leave out what is refused.
- The methods of `Database` ask the application nothing: whoever holds the handle can back up, restore, migrate, check and close the database, register routines, and open a session of any principal. Give it only to trusted code.
- `lpg` does not authenticate: it trusts the principal that the application names for a session.

### Differences from Neo4j

`lpg` follows Neo4j's defaults where the GQL standard leaves a choice. These differences are intentional:

- `SET` reads the graph as it was before the statement, for every item and every row. `SET a.v = b.v, b.v = a.v` exchanges the two values.
- Two assignments to one property of one element in one row of a `SET` fail with 22G0M. When two rows assign different values, the last row decides.
- A FLOAT64 result that is infinite or not a number fails with 22003, and a division by zero with 22012. An INT64 result out of range fails with 22003, except in `SUM`, whose total becomes a FLOAT64.
- `-0.0` equals `+0.0` in comparisons and in the order.
- The conditions of `WHERE` and `CASE` must be Boolean.
- `1 < 2 < 3` compares the result of `1 < 2` with 3: it is not a conjunction, and gives null.
- `STDDEV_SAMP` of one value is null.
- `SIZE` takes lists only. `CHAR_LENGTH` gives the length of a character string.
- Points have no components: `p.x` fails with 22G03.
- Writing to an element that the same transaction deleted fails with 22G11.
- Nodes, edges and paths have no order: comparing them with `<` or `>` gives null.
- `TRIM` without a character removes only the space character U+0020.
- `+` adds numbers, instants and durations; `||` joins character strings, lists and paths.
- Deleting a node that still has edges, without `DETACH`, fails at the statement with G1001, not at the commit.

[Unreleased]: https://github.com/FlavioCFOliveira/lpg/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/FlavioCFOliveira/lpg/releases/tag/v0.1.0
