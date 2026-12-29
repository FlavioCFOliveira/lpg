# lpg

An embeddable Rust library (crate) for Labeled Property Graph (LPG) databases, queried with GQL (ISO/IEC 39075:2024).

## What the crate is

- A library that an application links into its own process. The primary interface is an in-process, asynchronous Rust API that runs GQL and returns results.
- A persistent graph database engine: on-disk storage with an in-memory cache, ACID transactions and a full, persistent GQL catalog.
- Optionally, the Bolt protocol endpoints, both server-side and client-side, layered on top of the Rust API. They are behind the cargo feature `bolt`, which is off by default. The documentation of the module `bolt` shows how to use them, and lists the differences from Neo4j that a driver can see.

The crate is not a server process. It does not open sockets, negotiate TLS or accept connections; the application does, and hands the crate a connection through an abstraction the crate defines.

## Status

The current version is 0.2.0. The API and the on-disk format may change in any 0.x release, and `lpg` is not ready for critical production data yet: the [release notes](docs/releases/0.2.0.md) say why, and hold a minimal program, the upgrade from version 0.1.0 and the known limitations. [CHANGELOG.md](CHANGELOG.md) lists what each version contains. [`docs/supported-features.md`](docs/supported-features.md) lists the optional GQL features that the crate supports, and [`docs/gql-conformance.md`](docs/gql-conformance.md) states how it conforms to the standard, and the limits of that statement. Version 0.2.0 supports the 228 optional features of the 2024 edition, within those limits; version 0.1.0 supports 44.

## Scope

This section states what the crate is meant to contain. "Status" says what the current version contains.

- GQL sessions, transactions and catalog semantics, exposed through the Rust API.
- Full conformance to ISO/IEC 39075:2024 as the target: minimum conformance plus all optional features, delivered in phases, with a public list of supported feature IDs.
- Bolt versions 5.0 to the latest 6.x, carrying GQL only (cargo feature `bolt`).
- A graph-algorithm library for analytics.
- Online backup and restore, bulk import and export, and on-disk format migration.

## Non-goals

- Replication, clustering and sharding.
- Query languages other than GQL, including SQL/PGQ, Cypher, Gremlin and SPARQL.
- Full-text and vector search.
- Access to one database from more than one process.

## Application-provided abstractions

The crate defines the following abstractions (traits). The application implements them:

- **Transport**: Bolt server and client connections (a stream that implements tokio's `AsyncRead` and `AsyncWrite`).
- **Authentication and authorisation**: receives an authentication scheme and credentials, and returns a principal or a refusal, which only the Bolt endpoints use; authorises each catalog and data action before the crate performs it.
- **Storage**: optional; the crate provides a default filesystem implementation.
- **Metrics sink**: receives the crate's metrics.
- **Graph type resolver**: optional; from a principal and a URI, returns the text of the graph type that `CREATE GRAPH TYPE … AS COPY OF '<uri>'` names.
- **Procedures and functions**: the application's procedures and functions, registered on each open database and invoked with `CALL`.

## Key commitments

- **Durability**: a commit returns only after its log records are on stable storage. Group commit is allowed.
- **Isolation**: serializable by default; snapshot isolation as an additional mode.
- **Concurrency**: many threads in one process read and write concurrently. Reads never block and are never blocked by writes. Writers wait on write locks.
- **Recovery**: from process crash, power loss and operating-system crash, including torn page writes. Corruption is detected by checksums and reported: at open, the database is not opened; while open, the database becomes unusable until it is reopened. Media failure is repaired by restoring a backup.
- **Standard GQL only**: no syntax beyond the standard. Indexes and constraints are managed through the Rust API. Extensions are procedures and functions registered through the API and invoked with `CALL`.
- **Platform**: Linux only; Rust edition 2024 with `std`; public API asynchronous on tokio; `unsafe` code forbidden.
- **Dependencies**: minimal, widely used and maintained, with licences compatible with MIT, checked by `cargo-deny`.
- **Versioning**: SemVer, with 0.x releases unstable; version 1.0 requires full GQL conformance; a versioned on-disk format with explicit migration; published on crates.io as `lpg`.
- **Performance**: targets are set from a measured baseline and are not yet defined.

## Specification

The functional specification is in [`docs/functional-spec/`](docs/functional-spec/README.md). It holds the requirements with stable identifiers, the glossary and the open questions.

The technical specification, which states how the crate is built, is in [`docs/technical-spec/`](docs/technical-spec/README.md).

## Licence

MIT. See [LICENSE](LICENSE).
