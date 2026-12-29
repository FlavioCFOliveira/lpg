# Changelog

All notable changes to `lpg` are recorded in this file. The format follows [Keep a Changelog 1.1.0](https://keepachangelog.com/en/1.1.0/), and the project follows [Semantic Versioning 2.0.0](https://semver.org/spec/v2.0.0.html). Versions 0.x are unstable: the API and the on-disk format may change between them.

## [Unreleased]

## [0.2.0] - 2026-12-29

This version adds the Bolt endpoints and the rest of the optional features of GQL, corrects defects of version 0.1.0 that gave wrong results without an error, and changes the on-disk format. The [release notes](docs/releases/0.2.0.md) say how to upgrade, which statements change their result, what to check in data that version 0.1.0 wrote, and the known limitations.

### Added

- **Bolt endpoints**, behind the cargo feature `bolt`, which is off by default. They speak Bolt 5.0 to 5.4, 5.6 to 5.8, 6.0 and 6.1, and carry GQL only. The application opens or accepts the connections and does the TLS. The documentation of the module `bolt` lists the differences from Neo4j that a driver can see.
  - `bolt::Server` serves a `Database` to Neo4j drivers. The official drivers for Python, Go, Java, JavaScript and .NET are tested with it.
  - `bolt::Client` runs statements and transactions on a Bolt server.
  - The server asks `Authoriser::authenticate` for the principal of the credentials that a client sends, and `Authoriser::impersonate` when it asks to act as another. Both exist in version 0.1.0, where nothing calls them; by default they refuse.
  - Ten metrics whose names start with `bolt.`, in `obs::names::bolt`.
- **All 228 optional features of GQL**, where version 0.1.0 has 44. [`docs/supported-features.md`](docs/supported-features.md) lists them, and [`docs/gql-conformance.md`](docs/gql-conformance.md) states how the crate conforms, with what the standard leaves to the implementation. Both rest on the public parts of the standard, because the project has no copy of its text. No claim is made for Corrigendum 1 of 2026; the statement lists its changes that are known, and what the crate does on each. The main additions:
  - *Queries*: `UNION`, `EXCEPT`, `INTERSECT` and `OTHERWISE`; `GROUP BY`; `ORDER BY` on any expression, with `NULLS FIRST` and `NULLS LAST`; `CALL { … }`; `OPTIONAL CALL`; the clause `AT`; variable, graph and binding table definitions; `FOR … WITH ORDINALITY` and `WITH OFFSET`.
  - *Patterns*: the path modes `WALK`, `TRAIL`, `ACYCLIC` and `SIMPLE`, optional edges with `?`, the label wildcard `%`, abbreviated and simplified path patterns, path pattern unions, match modes, and conditions inside a path, which may read the variables of other path patterns, also when these read its own (#627).
  - *Undirected edges*, `~[]~`, in `INSERT`, patterns, graph types, algorithms, import and export. Neo4j has none: over Bolt such an edge is a relationship whose direction means nothing.
  - *Expressions*: `CAST`, `IS TYPED`, `IS LABELED`, `IS DIRECTED`, `ELEMENT_ID`, `PROPERTY_EXISTS`, the mathematical functions, `TRIM` and its variants, percentiles, and `CARDINALITY` of a path.
  - *Values*: integers of 8 to 256 bits, signed and unsigned; decimals of up to 38 digits, also as literals such as `1.5`; floats of 16 to 256 bits; record and byte string literals; hexadecimal, octal and binary integers, and `_` between digits; strings without escapes, `@'…'`; graph references and binding tables.
  - *Graph types*: named element types, key and implied labels, `NOT NULL`, strings and numbers with a length or precision, and lists, records, points and byte strings as property types.
  - *Catalog*: `IF EXISTS`, `IF NOT EXISTS`, `LIKE`, `AS COPY OF`, and catalog statements beside data statements in one block, which may use the graphs, types and schemas that it creates.
  - *Sessions and transactions*: `SESSION SET` and `SESSION RESET`, session parameters and time zone, and `START TRANSACTION READ ONLY`, in which a write fails with 25G03.
  - Comments that start with `//` or `--`.
- In the Rust API: `Session::time_zone`, `set_time_zone`, `reset` and the other `reset_` methods, `graph` and `graph_path`; `TransactionOptions::access_mode`; `TypeSpec::Declared`; `Parameter::table`, `Parameter::graph` and `Parameter::or_null`, with `ReadContext::rows`, `ReadContext::query_on` and `WriteContext::execute_on`, for procedures that take a table or a graph.
- `InputFile::edge_type` also gives a type to the edges of a GraphML or JSON Lines file that have none (#580), such as those that NetworkX writes. Before, it was read for CSV files only and ignored for the others, and such an edge was an invalid record. It still is one without this setting; the message names the field.
- `show_catalog()` has a fifth column, `definition`: the text that re-creates a graph type.
- Status objects with diagnostic records: `Summary::statuses`, `Error::record` and `Error::additional`.
- `GraphTypeResolver` and `Options::graph_types`, with which the application gives the graph types that `CREATE GRAPH TYPE … AS COPY OF '<uri>'` names.
- `Value::integer`, `Value::float128` and `Value::float256`, and the types `Numeric` and `Decimal`, for the new numbers.

### Changed

- **On-disk format 5.** A database of version 0.1.0 (format 4) is refused until `Database::migrate` has run. A database that was not closed cleanly, for example after a crash, is refused by the migration too (51N41) and stays unchanged: open and close it with version 0.1.0 first. The migration writes one block of the file `CONTROL` and copies no data, but version 0.1.0 cannot open the database afterwards. A backup made by version 0.1.0 is refused by `Database::restore` (51N40): restore it with version 0.1.0, close it, and then migrate it. A native dump of version 0.1.0 can be imported.
- **`USE` ends with its statement** (#584). After `NEXT`, a statement without `USE` reads and writes the current graph of the session, or of the block it is in. In version 0.1.0 the graph of the `USE` before `NEXT` stayed in use, so `USE g MATCH (n) RETURN n.x AS x NEXT INSERT (:P {x: x})` inserted into `g`; now it inserts into the graph of the session, and no error reports the difference. Write `USE g` again after `NEXT`.
- **A path is returned once, however the steps of its pattern share its edges out** (#572). In version 0.1.0, `MATCH p = (a)-[:K]->{1,2}()-[:K]->{1,2}(b)` returned a path of three edges twice, as one edge and then two, and as two and then one; Neo4j does so too. Now it returns the path once, as the published description of GQL patterns states, so `COUNT(*)` over such a pattern can be lower, and no error reports the difference. This concerns two or more quantifiers without a fixed count and without a variable in or between them. To get one row for each way again, name the node between them, as in `(a)-[:K]->{1,2}(m)-[:K]->{1,2}(b)`.
- **A decimal literal such as `1.5` is a decimal**, `Value::Numeric`, and not a `Value::Float`. Version 0.1.0 refused it. `1.5e0` is a float, as before.
- Two paths are ordered by `<` and `>`. Before, the comparison gave null; it still does for nodes and edges.
- `CURRENT_GRAPH` in a later part of a statement, as in `USE g MATCH … USE CURRENT_GRAPH MATCH …`, means the graph in use where the statement starts. Before, it meant the graph of the part before it.
- Floats follow IEEE 754: a result out of range is an infinity, and a division by the float zero is an infinity or NaN. Before, these failed with 22003 and 22012. Integers fail as before.
- In a graph of a closed type, `INSERT`, `SET` and imports adjust a value to the length, scale or precision that its property declares. A string that is too long fails with 22001 unless only spaces are cut. This holds for the four import formats, so an open graph can be exported and imported into a closed one; only the import of a database dump keeps every value as it is.
- The summary of a statement with a warning has the GQLSTATUS of the warning, such as 01G11 when an aggregate function skipped a null, in place of 00000 or 00001.
- `GqlStatus::description` puts a colon between the class and the subclass: `data exception: division by zero`. Before, it put a comma.
- Code that uses the Rust API may need changes: `Value`, `PropertyType` and `TypeSpec` have new variants, `TypeSpec` is no longer `Copy`, and `Options`, `TransactionOptions` and `Summary` have new fields.
- A commit that fails after its record began to be written fails with 08007, "transaction resolution unknown", and the failure as its cause: the transaction may be stored, so check it before running it again. Before, it failed with 50N00 or 08N09, as a commit that stored nothing. A panic of the application's metrics sink or `tracing` subscriber after a commit also gives 08007, not 50N00.
- Errors carry the causes that Neo4j sends: 42N45 or 42I06 for a syntax error, 42N62 for an undefined variable, 42N38 for a repeated column name, 42N81 for a missing parameter, 22N27 for a wrong type, 22N28 for a division by zero and 22N80 for a repeated unique value.
- A parameter with a negative number for `LIMIT` or `OFFSET` fails with 22G02. Before, it failed with 22G03.
- The metrics `transaction.committed` and `transaction.rollbacks` do not count a commit that ends with 08007; the event `commit_unknown` reports it.
- New dependency: `num-bigint` 0.4. With the feature `bolt`, also the features `io-util` and `time` of tokio, which bring the crate `bytes`. The minimum Rust version stays 1.89.

### Performance

No measurement compares this version with 0.1.0. The figures below compare the code before and after the performance work of this version, on LDBC SNB scale factor 1 with equal results, or on the micro and engine suites of `tools/lpg-bench`. The [release notes](docs/releases/0.2.0.md#performance) give the conditions.

- The LDBC BI queries take 64 % less time in total (18 of the 20: BI19 and BI20 were not part of this figure), and the LDBC Interactive reads and scans 38 % less, on an x86 machine.
- An aggregation keeps a group in about a quarter of the memory, so that more groups fit in memory before it uses temporary storage.
- Recovery, commits and concurrent loads do less work on the storage trees: a recovery of 10 000 transactions takes 85 % less time on an ARM64 machine, and a load by 1 to 4 concurrent writers 18 to 22 % less on x86 and ARM64.
- A query whose value comes from an earlier part of the statement can use an index on it (#527).
- **Slower than before the GQL work, measured before the performance work and still open:** the LDBC short reads by 2 to 7 % (#637), the encoding of index keys by 31.5 % (#638), the writing of rows to temporary storage by 10 to 21 % (#639), and the parsing and planning of a short statement by 4 to 5 % (#640).

### Fixed

- **`REMOVE` removes a label or property whose name the same statement created** (#650). Before, `INSERT (n) SET n:New REMOVE n:New` left the label `New` on the node, and `SET n.k = 1 REMOVE n.k` the property, without an error, when nothing in the database had ever had that name. Version 0.1.0 has this defect.
- **An edge type written with a left arrow keeps its direction** (#602). Version 0.1.0 stored `(:B)<-[:T]-(:A)` and `CONNECTING (b <- a)` in a graph type with the two ends exchanged, so a closed graph of that type accepts edges from `B` to `A` and refuses those from `A` to `B` with G2000. The migration does not repair a stored type, because it does not say how it was written: the graph goes on refusing the right edges. If you created such a type with version 0.1.0, the [release notes](docs/releases/0.2.0.md#edge-types-written-with-a-left-arrow) say how to check for it and how to repair it.
- **`MATCH` no longer loses rows when a path search binds one of two names of a node** (#611). Before, a statement gave fewer rows than it should, or none, without an error; `OPTIONAL MATCH` gave a row of nulls. This happened when two parenthesized path patterns met in a node that each of them named, and a path pattern with `ANY` or `ANY SHORTEST`, written before them in the same `MATCH`, used the second name: `MATCH ANY SHORTEST (a)-[:S]->(n), ((c)-[:R]->(m)) ((n)-[:R]->(d))`. Version 0.1.0 has this defect. With that version, write the path pattern with `ANY` or `ANY SHORTEST` last in the `MATCH`.
- **A path search no longer chooses among the wrong paths** (#614). A path pattern with a prefix such as `ANY` or `ALL SHORTEST` may now share only the variables of its two end nodes with other path patterns and with earlier statements; any other shared variable fails with 42000. Before, `MATCH (m:B) MATCH ALL SHORTEST (a)-[]->{0,1}(m)-[]->(b)` chose among the paths through `m` and could return paths that are not the shortest, without an error. Version 0.1.0 has this defect. Give the inner node a name of its own and compare it after the search, which works in both versions: `MATCH (m:B) MATCH ALL SHORTEST (a)-[]->{0,1}(x)-[]->(b) WHERE x = m`.
- **A pattern no longer matches the elements of another graph** (#613). When a variable was bound in one graph and a pattern of another graph named it again, `MATCH` gave the element of the first graph and read its labels, properties and edges there, without an error: `USE g2 MATCH (n) RETURN n NEXT USE g1 MATCH (n) RETURN COUNT(*)` counted the nodes of `g2`. Now such a pattern matches nothing. Version 0.1.0 has this defect. With that version, do not name a variable of one graph in a pattern of another.
- **A write to an element of another graph fails with 22G03** (#616). Before, `SET`, `REMOVE` and `DELETE` left such an element as it was and reported success: `USE g2 MATCH (n) RETURN n NEXT USE g1 MATCH (m) SET n.x = 1` changed nothing. The whole statement now fails and changes nothing. Version 0.1.0 has this defect. With that version, write an element only in a statement part that uses its own graph.
- **A `SET` that changes more than eight elements in one row applies all its items before it checks a constraint** (#617). Before, it checked the first eight elements without the later items, so a statement whose result was valid could fail with 22N79. In version 0.1.0, write the items of one element next to each other, or change at most eight elements in one `SET`.
- **A valid statement no longer fails with 42001 because of its length** (#620). The parser corrects a wrong first reading of a part of the text, such as `NODE label LABEL Person` in a graph type or `graph / x IS NULL` in an expression. Before, it did so at most 256 times in one text, and a longer text of such parts was refused.
- **A time limit, a cancel and a termination stop a statement while its text is parsed** (#628), and so do a dropped future and, over Bolt, `RESET` and the end of the connection. Before, the request ended when the parse did, with 42001 if the text was wrong, and until then its session stayed busy. A long text can be made so that it takes long to refuse, so an application that passes on texts from others was exposed. Version 0.1.0 has this defect: with it, bound the length of such texts. The work for a text of 1 MiB is now bounded to some seconds.
- **An `OPTIONAL MATCH` without a match gives NULL for a second name of a node** (#633). In `MATCH (n) OPTIONAL MATCH (n) ((m)-[:R]->(c))`, `m` is a second name of `n`. When `n` had no such edge, `m` was the node in place of NULL, so a later `SET` or `DELETE` of `m` changed or deleted it, without an error.
- **A native dump of one graph holds the names of that graph only** (#629). It held the labels, edge types and property names of the whole database, those of other graphs, deleted elements and rolled-back transactions included, but none of their data. A dump that version 0.1.0 made of one graph has these names; before you give such a file to others, make it again. Dumps of earlier versions are read as before, and the format is the same.
- **A read by a name that the database has never had takes part in serializable isolation** (#625). A property, an edge type of `gds.linkprediction.*` or a label or property of `point.nodesWithinDistance` and `point.edgesWithinDistance` that no element had before gave NULL or no row without a trace. When another transaction wrote the first element with that name in the meantime, both committed, although no order of the two explains the result: `MATCH (d:D) WHERE d.v IS NULL …` against `MATCH (d:D) SET d.v = 1`. Now one of them fails with 25N11. Version 0.1.0 has this defect, confirmed for the property; snapshot isolation is not concerned.
- `SET`, `REMOVE` and `INSERT` accept a variable that holds a node or an edge as a value (#621, #615), as `DELETE` does: `FOR n IN $ns SET n.x = 1` and `FOR n IN $ns INSERT (n)-[:K]->(:Q)`. Before, they failed with 42000. An element that was deleted in the meantime fails with 22G11, or with G1002 as the end of a new edge.
- **The text of a date-time with a named zone has the whole offset** (#623), seconds included: `1854-06-27T23:59:55+05:53:28[Asia/Kolkata]`. Before, the offset was rounded to the minute. In 22 zones, all before 1953, a repeated local time has two offsets that this did not tell apart, so an export in CSV, JSON Lines or GraphML, or a cast to a string and back, could give another instant without an error. Version 0.1.0 has this defect. With that version, use the native dump, which is not affected. Texts of version 0.1.0 are still read.
- `gds.similarity.jaccard` takes `0.0` and `-0.0` as one value, as the comparison of numbers does (#603). Before, `[0.0]` and `[-0.0]` had the similarity 0 in place of 1, and a list with zeros of both signs and NaN could end the call with an error.
- `point.distance` gives the distance of opposite points of the globe (#609). Before, rounding made it NaN for some pairs, and a search by distance did not find such a point.
- **A write that reads much no longer fails with 51N72 while memory can be freed** (#636). In a serializable transaction, the record of what was read could fill the memory cap; a lock or a write then failed with "memory cap reached", although that record can be shortened. `MATCH (c)-[:R]->(a), (c)-[:R]->(b) WHERE a.k < b.k INSERT (a)-[:T]->(b)` failed so under a small cap. The shorter record can make a commit fail with a serialization conflict (25N11) that is not real, as before in other reservations: run the transaction again. Version 0.1.0 is affected. The same holds for an index search in a transaction that has written (#641), and for the commit (#649).
- **A statement no longer fails with 51N72 because of memory that it does not need any more** (#656, #659 to #662). In version 0.1.0, a part of a statement that had ended, such as an `EXISTS`, a `VALUE`, an aggregate with `DISTINCT` or what is below a `LIMIT`, kept its memory while the next parts ran, so a statement with many of them could fail under a small memory cap. A `COLLECT_LIST` with a grouping key could fail when the aggregation used temporary storage. In both cases the statement failed, and gave no wrong result.
- **A write no longer fails with 51N72 beside memory that its own finished input still holds** (#673). A statement that reads and then writes now gives that memory back before its writes begin. Whether version 0.1.0 has this defect was not tested.
- `create_constraint` reports 51N72 when the memory cap does not hold the new constraint (#612). Before, it failed with 22N11, "invalid argument".
- A statement returns the rows that come before a row that fails, and then the error. Before, those rows were lost, and a `LIMIT` that did not need the failing row failed too.
- A row that `OFFSET` or `LIMIT` leaves out can no longer fail the statement through an expression of `RETURN`, or of any definition of the `LET` directly before the page (#653).
- A node that the pattern excludes can no longer fail the statement through a predicate inside a quantified step.
- A duration plus or minus a duration, or times an integer, fails with 22015 only when the result is out of range. Before, `DURATION 'PT1.5S' * 9007199254740992` failed.
- A restored database has an identity of its own. Before, it shared that of its source, so files of the two could be exchanged without an error at open. Two databases that version 0.1.0 restored from one backup still share theirs after the migration.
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

[Unreleased]: https://github.com/FlavioCFOliveira/lpg/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/FlavioCFOliveira/lpg/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/FlavioCFOliveira/lpg/releases/tag/v0.1.0
