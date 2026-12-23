---
title: Validation of the expected values
status: frozen record
last-reviewed: 2026-12-23
related:
  - ../README.md
  - ../../technical-spec/quality-and-testing.md
---

# Validation of the expected values (rmp #470)

The values that lpg's tests expect about data, checked with programs that are not lpg. Values from the openCypher and opengql TCKs, gql-compat, LDBC, Graphalytics and the ISO inserts are trusted as published. The oracles of `src/algo` have their own record.

- **Subject**: branch `wt/13-expected`, commit `032d1bb` (which holds the fixes of rmp #471, #474 and #475) with the last changes of `tools/expected-values/` and `src/test_support/record.rs` of rmp #470. The import, LDBC, Portal BASE and `values.py` rows were measured before the merge that made `032d1bb`, on `267cbe6` with the changes of #470 and #475.
- **Mechanism**: Neo4j Community 2026.09.0 in a container (`CYPHER 25`, 1 GiB heap), Python 3.14 (standard library, and the `tzdata` package, IANA 2026f, for the zone links).
- **Method**: [TS-30](../../technical-spec/quality-and-testing.md#ts-30-testing-and-conformance), "Expected values".

## Results

| What | Compared | Agree | Recorded reason | Wrong in lpg | Not compared |
|---|---|---|---|---|---|
| Statements that the tests run (`compare.py`) | 25 757 | 15 659 (2 184 refused by both) | 534 | 0 left (rmp #475 fixed) | 9 564 |
| Grid of edge arguments of functions, operators and casts, points and graph elements included (`grid.py`) | 28 901 | 21 359 (2 210 refused by both) | 1 338 | 0 | 6 204 |
| Texts of a CSV import (`import_texts.py`) | 136 | 113 | 23 | 0 | 0 |
| Portal BASE figures, whole data, in Python (`portal_base.py`) | 142 767 | 142 767 | 0 | 0 | 0 |
| Portal BASE figures of 10 000 contracts, on Neo4j | 8 190 | 8 190 | 0 | 0 | 0 |
| LDBC: published Cypher against lpg's GQL texts, 21 queries on 200 random graphs, both on Neo4j (`ldbc.py`) | 12 600 | 12 600 | 0 | 0 | 0 |
| LDBC: lpg's GQL texts, lpg against Neo4j, with the set-up statements | 1 512 | 1 492 | 0 | 0 | 20 (a `LIMIT` over ties) |
| Distances, order of values, zone links (`values.py`) | 285 | 285 | 0 | 0 | 0 |

"Agree" counts the statements that both refuse. The recorded reasons are in `tools/expected-values/reasons.json`, each with its rule or decision. Two of them also check lpg's answer: the closed trails under a path selector must equal the enumeration of all trails of the recorded graph (`trails.py`; 608 of 608 recorded statements do), and a comparison of nodes, edges or paths may differ only where lpg's value is NULL. "Not compared" holds the statements without an equivalent in Neo4j Community and those that it cannot finish.

Two published LDBC texts were repaired before the comparison, because their results are artefacts of the text: IC1 (`[[null, null, null]]` for a person without a university) and IS7 (`CASE r WHEN null`). `ldbc.py` states both.

## Found

- **lpg counted no labels of inserted nodes** (`labels_added` was 0; rmp #475). Fixed.
- **Three opengql TCK scenarios passed although their set-up failed**, because the runner took the error of the set-up for the expected one: `Debug.feature` [4], `CREATE1` [4], `DROP1` [3]. They are now listed as failing in the set-up.
- **The runner took the side effects from lpg's counters**, so a wrong counter could not fail a scenario of the project whose expected value was taken from lpg. It now compares the graph and the catalog before and after the statement.
- **One expected count is not Neo4j's, although its test said so**: `SET n = {x: 1, y: NULL}` counts 3 changed properties in lpg and 4 in Neo4j, which counts the null there and not in `SET n.y = NULL`. The comment is corrected.
- **The first grid could not find rmp #474** (`<=` of two equal points was NULL): it held no points, nodes, edges or paths. It holds them now, with their functions. The first comparison also accepted 11 rows of the same defect (a NaN in a list) as a recorded reason; that reason is removed, and the rows agree since #474.
- **Wrong results of Neo4j 2026.09.0**, each contradicted by its own answer to an equivalent statement or by its own graph:
  - `ANY SHORTEST (a:S)-[:R]-{1,3}(a)` omits closed trails, and `ALL SHORTEST (a:S)-[:R]-{1,}(a)` returns paths with an edge that does not join the nodes beside it.
  - `MATCH (n0:B)-[e0]->(n1) RETURN count(e0.w)` counts a null.
  - `NOT a > b` of two equal points is TRUE, while `a > b` is NULL. The comment of the test of #474 said that all its rows are Neo4j's; it is corrected.

## Not compared

Neo4j Community has no equivalent for these, so their expected values rest on the source given, or on none.

| Values | Source |
|---|---|
| Scenarios 3, 4, 7, 8, 9 and 14 of `approved-features.feature` (`USE`, `CREATE GRAPH`, one transaction on two graphs, a closed graph type) | None outside the project; the statements follow ISO/IEC 39075 and gql-compat has no scenario of them |
| Scenario 13 (a write outside a closed graph type) | The code `G2000`, graph type violation, of the standard's conditions table (`docs/standards/iso-iec-39075/ed-1/`) |
| Records, byte strings, `IS TYPED`, `IS TRUE`, `SELECT`, graph types and catalog statements | ISO/IEC 39075; the truth tables of clause 19.6 are written out in `src/query/expr/tests.rs` |
| Existence, type and key constraints | None: Neo4j has them in the Enterprise edition only |
| Texts of JSON Lines, GraphML and lpg's own dump (`src/ops/bulk/tests`) | The GraphML schema and TS-26; `neo4j-admin database import` reads CSV only |
| Record encodings and index keys, byte by byte (`src/types`, `src/index`) | None: internal formats. The order that the keys must keep is compared (`values.py`) |
| Which transaction commits, waits or fails (`src/index/tests.rs`, `src/api/tests/stop`) | None: a property of lpg |
| `PATH [...]` and `path \|\| path` (`src/query/functions/path.rs`) | None in Neo4j; the 18 grid statements were read against the definition: the elements of the path, 22G0Z when an edge or the second path does not join, NULL for a NULL element |
| Statements on graphs above 1 MiB of log, texts above 2 000 characters, elements as parameters, the limits of lpg | None; the counts that they return follow from the size of the data that the test makes |
| Figures of the Portal BASE oracle on Neo4j beyond the first 5 000 contracts of 2012 and 2025 | Recomputed in Python over the whole data |

## Statements by test file

Counts of `compare.py` over the statements that the tests ran, repeated ones included. "Refused by both" compares that both fail, not the code: lpg's codes follow GQL and Neo4j's its own table; the pairs of codes were read, with samples of their statements, and none showed a different cause.

| File | Tests | With statements | Agree | Refused by both | Recorded reason | No equivalent | Other |
|---|---|---|---|---|---|---|---|
| `src/api/tests/api.rs` | 14 | 13 | 87 | 0 | 2 | 16 | 0 |
| `src/api/tests/auth.rs` | 7 | 6 | 5 | 0 | 0 | 13 | 0 |
| `src/api/tests/authz.rs` | 23 | 21 | 98 | 6 | 0 | 5807 | 0 |
| `src/api/tests/bulk.rs` | 3 | 3 | 7 | 0 | 0 | 8 | 0 |
| `src/api/tests/limits/bounds.rs` | 8 | 6 | 38 | 0 | 0 | 47 | 0 |
| `src/api/tests/limits.rs` | 10 | 10 | 90 | 0 | 0 | 24 | 0 |
| `src/api/tests/nan_unique.rs` | 3 | 3 | 7 | 0 | 0 | 15 | 0 |
| `src/api/tests/obs.rs` | 7 | 5 | 13 | 3 | 1 | 3 | 0 |
| `src/api/tests/procs.rs` | 11 | 10 | 206 | 8 | 6 | 122 | 0 |
| `src/api/tests/stop/background.rs` | 14 | 14 | 41 | 0 | 3 | 13 | 0 |
| `src/api/tests/stop/ends.rs` | 17 | 17 | 59 | 0 | 2 | 9 | 0 |
| `src/api/tests/stop/rollback.rs` | 6 | 6 | 32 | 1 | 0 | 6 | 0 |
| `src/api/tests/stop.rs` | 24 | 24 | 90 | 3 | 13 | 49 | 0 |
| `src/ops/bulk/tests/robust.rs` | 74 | 11 | 18 | 0 | 1 | 242 | 0 |
| `src/ops/bulk/tests/types.rs` | 6 | 6 | 0 | 0 | 0 | 721 | 0 |
| `src/query/binder/tests.rs` | 6 | 1 | 0 | 0 | 0 | 1 | 0 |
| `src/query/cache/tests.rs` | 12 | 11 | 1093 | 2 | 0 | 1 | 0 |
| `src/query/exec/asserting/tests.rs` | 2 | 1 | 3 | 0 | 0 | 0 | 0 |
| `src/query/exec/bounds_tests.rs` | 15 | 14 | 342 | 2 | 5 | 337 | 0 |
| `src/query/exec/duration_tests.rs` | 4 | 4 | 638 | 86 | 39 | 84 | 0 |
| `src/query/exec/element_cache_tests.rs` | 5 | 4 | 9 | 0 | 0 | 2 | 0 |
| `src/query/exec/flight_tests.rs` | 18 | 17 | 39 | 5 | 0 | 31 | 0 |
| `src/query/exec/for_tests.rs` | 4 | 4 | 10 | 2 | 1 | 42 | 0 |
| `src/query/exec/limit_tests.rs` | 6 | 5 | 4 | 24 | 0 | 198 | 0 |
| `src/query/exec/path_tests.rs` | 10 | 10 | 2647 | 6 | 23 | 19 | 0 |
| `src/query/exec/spill_ops_tests.rs` | 10 | 8 | 2 | 0 | 1 | 24 | 0 |
| `src/query/exec/spill_tests.rs` | 6 | 2 | 1 | 0 | 0 | 9 | 0 |
| `src/query/exec/spill_write_tests.rs` | 7 | 5 | 1 | 0 | 1 | 15 | 0 |
| `src/query/exec/statement_tests.rs` | 7 | 7 | 142 | 19 | 106 | 5 | 0 |
| `src/query/exec/tests.rs` | 34 | 32 | 5069 | 10 | 7 | 59 | 0 |
| `src/query/exec/value_query_tests.rs` | 4 | 4 | 19 | 3 | 1 | 0 | 0 |
| `src/query/exec/write.rs` | 2 | 1 | 2 | 0 | 0 | 0 | 0 |
| `src/query/exec/write_delete_tests.rs` | 18 | 18 | 75 | 9 | 5 | 807 | 0 |
| `src/query/exec/write_limit_tests.rs` | 4 | 4 | 12 | 0 | 0 | 70 | 0 |
| `src/query/exec/wrong_data_tests.rs` | 18 | 17 | 523 | 1125 | 234 | 359 | 0 |
| `src/query/functions/tests.rs` | 1 | 1 | 416 | 94 | 0 | 0 | 0 |
| `src/query/graph_type/tests.rs` | 2 | 1 | 0 | 0 | 0 | 200 | 0 |
| `src/query/plan/tests.rs` | 11 | 8 | 76 | 0 | 0 | 0 | 0 |
| `src/query/unicode/framework_tests.rs` | 1 | 1 | 614 | 0 | 0 | 0 | 0 |
| `src/tck/mod.rs` | 7 | 5 | 300 | 282 | 9 | 109 | 0 |
| `src/test_support/runner.rs` | 2 | 2 | 647 | 494 | 74 | 90 | 0 |
| **Total** | 443 | 342 | 13475 | 2184 | 534 | 9557 | 0 |

A test that is not in the column "With statements" states no result of a statement: it is about memory, encodings, parsing, plans or transactions. The parser is compared with the reference parser generated from `GQL.g4` (`tools/gql-oracle/`).

## Reproduce

Run the tests, one process each, with `LPG_STATEMENT_LOG=<directory>`; start a Neo4j that holds no data, its port published on 127.0.0.1; then:

```sh
cd tools/expected-values
python3 compare.py --bolt HOST:PORT --restart '<command>' --out OUT <directory>/*.jsonl
python3 inventory.py OUT/summary.tsv     # the table above
python3 grid.py statements.jsonl ../../src/types/tests.rs   # edge arguments, for LPG_STATEMENTS
python3 ldbc.py --help
python3 portal_base.py --help
python3 import_texts.py --help
python3 values.py --help
```
