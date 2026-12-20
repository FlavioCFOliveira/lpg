# Open-source references: procedure

Read this before every design or architecture decision and before implementing a component. `CLAUDE.md`, "Open-source references", gives the rules; this file gives the procedure and the reference lists.

## Procedure

1. **Find what already exists.** Identify the Rust crates and the open-source projects that already solve the problem, wholly or partly. Use only references that are trustworthy for the problem and whose licence allows reading their source. For each crate, state whether it is used as a dependency or only studied.
2. **Study the source.** Clone the reference's public repository under `/tmp/<project>` (or reuse the clone there) and read the code. Source code is the most reliable source; official documentation and papers come next.
3. **Decide from recurring patterns.** Base the decision on the approaches that recur across the references and on their documented reasons, not on new experiments. Skip projects that are not references for that specific problem.
4. **Adapt, then verify.** Implement the chosen approach originally in `lpg`, or copy it where the copying rules allow. Verify the result with tests, and with measurements where the acceptance criteria require them; experiment earlier only where the references do not settle the question.
5. **Improve only on evidence.** Depart from the reference approach only when a measurement shows a concrete improvement.
6. **Record.** For every critical decision, record in an rmp DECISION comment: the references studied (project and file), the shared pattern, the rejected options and the confirming evidence.
7. **Decide or ask.** When the references settle the question and meet the requirements, decide and record it. Ask the user only when the information is incomplete or contradictory; name the requirements involved and offer two to four options, the recommended one first.

A reference is a starting point. `lpg` may copy from it but must never depend on its code staying the same.

## Reference lists

- **Rust crates:** any crate that already implements the needed function; prefer the most widely used and maintained.
- **Storage and transactions** (pager, buffer pool, B+tree, WAL and group commit, checkpoint, recovery, MVCC, sort and bulk build, backup): Turso (`github.com/tursodatabase/turso`, MIT, `/tmp/turso`) and libSQL (`github.com/tursodatabase/libsql`, MIT, `/tmp/libsql`) first; then PostgreSQL (nbtree, bufmgr, xlog), SQLite, LMDB, LevelDB and RocksDB, redb, LeanStore, DuckDB, DataFusion.
- **Test strategy:** Turso and libSQL (deterministic simulator, concurrent simulator, `unreliable-libc` fault injection, differential oracle, fuzzing, stress, leak tests); Lucene's test framework for seeds, nightly and beasting.
- **Graph databases:** Memgraph; Neo4j for study only (see below).
- **GQL:** `opengql/grammar` is the authority for GQL syntax. The ISO/IEC 39075:2024 text is not available to the project.

## Copying code

- Copy code, wholly or partly, only when its licence is compatible with MIT (MIT, Apache-2.0, BSD, public domain) and it is useful to the crate.
- A reimplementation, translation or port of code, a concept or a solution from another language counts as a copy.
- A copy may stay as copied or evolve with the project.
- For every copy: keep the copyright and licence notices its licence requires; record its source (project, path, commit) next to the code and in the task's rmp log; it follows every rule of `CLAUDE.md`.
- **GPL projects are study-only:** Neo4j Community, MySQL, MariaDB, InnoDB, and GPL builds of WiredTiger. A mechanism first seen in one of them is implemented only when an independent non-GPL origin exists (a paper, PostgreSQL, SQLite, Turso or another permissively licensed engine), and the code and the task cite that origin. If none exists, drop the mechanism.

## GQL conformance artefacts

- These Apache-2.0 projects may be used as test artefacts, with their licence and attribution unchanged: `opengql/grammar` (including a parser generated from it in a test-only crate), `opengql/tck`, and the openCypher TCK (only the scenarios applicable to GQL).
- `gql-compat`: only its mandatory and condition cases, translated and attributed, as input to `lpg`'s own scenarios.
- `docs/standards/iso-iec-39075/` holds the official ISO/IEC 39075:2024 electronic inserts, unmodified. They are a supplementary source for what the grammar lacks (GQLSTATUS conditions, feature identifiers, implementation-defined items), not the grammar authority. Never edit them.
