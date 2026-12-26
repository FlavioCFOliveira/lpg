---
title: Open questions
status: draft
last-reviewed: 2026-12-26
related:
  - functional-requirements.md
  - non-functional-requirements.md
  - application-abstractions.md
  - graph-algorithms.md
---

# Open questions

Each item under "Open" is undecided. When the user decides an item, the decision is recorded in the affected requirements and the item moves to "Closed" with a pointer to them. Identifiers are never reused.

## Open

### OQ-001

Performance targets ([NFR-PERF-001](non-functional-requirements.md#performance)). The workloads and the comparison are decided ([NFR-PERF-002](non-functional-requirements.md#performance)). The baseline is measured: [performance baseline](../evidence/baseline/README.md), 2026-12-25. **The metrics and the numeric targets are open: the user chooses them from that report.** No absolute graph size is set; efficiency is judged on the reference hardware with the cache holding 1% to 10% of the data ([NFR-PERF-005](non-functional-requirements.md#performance), [NFR-PERF-006](non-functional-requirements.md#performance)).

### OQ-005

GQL implementation-defined choices, rules and corrigendum ([FR-GQL-001](functional-requirements.md#gql)). The ISO/IEC 39075:2024 text is not available to the project (user decision 2026-10-02). The authority for GQL syntax is opengql/grammar [S4] ([NFR-VER-002](non-functional-requirements.md#verification)); against it are verified the shape of a procedure call and the identifier characters ([FR-PROC-004](functional-requirements.md#procedures-and-functions)), dotted procedure references ([FR-ALG-007](functional-requirements.md#graph-algorithms)) and the absence of a directory-creation statement ([FR-CAT-005](functional-requirements.md#catalog)). The ISO electronic inserts [S45] are a supplementary source; against them are verified the feature identifiers GG01, GG02, GG03 ([FR-GQL-004](functional-requirements.md#gql)), GV39, GV40, GV41 ([FR-TYPE-001](functional-requirements.md#types)), GP18 ([FR-CAT-004](functional-requirements.md#catalog)) and the other identifiers of the supported feature set ([FR-GQL-002](functional-requirements.md#gql)), the conditions 25G01, 2D000 and 08000 ([FR-GQL-005](functional-requirements.md#gql)), the list of optional features ([FR-GQL-001](functional-requirements.md#gql), [FR-GQL-006](functional-requirements.md#gql)), the syntax-error code 42001 ([BR-GQL-001](functional-requirements.md#gql)), the absence of a serialisation-failure condition ([FR-TX-008](functional-requirements.md#transactions)) and the list of 117 implementation-defined items ([BR-GQL-002](functional-requirements.md#gql)). opengql/grammar, opengql/tck and the inserts are the provisional authority; every requirement that depends on the standard's Syntax Rules, General Rules or Conformance Rules is marked "provisional (OQ-005)", and the text may be obtained later. The supported feature set ([FR-GQL-002](functional-requirements.md#gql)) rests on gql-compat's placement rule [S55], not on the Conformance Rules. Since sprint 14 (2026-12-25) it holds the 228 optional features of the ISO features insert [S45], so the placement of a construct no longer decides whether it can be used, only the feature under which it is listed. Open until then: whether the implementation-defined subclass 25N11 chosen for the serialisation failure is permitted ([FR-TX-008](functional-requirements.md#transactions)); how the standard resolves the built-in, point and algorithm procedure names and the names of registered functions ([FR-API-006](functional-requirements.md#api), [FR-PROC-004](functional-requirements.md#procedures-and-functions), [FR-TYPE-002](functional-requirements.md#types), [FR-ALG-007](functional-requirements.md#graph-algorithms)); whether the placement rule of the supported feature set matches the Conformance Rules ([FR-GQL-002](functional-requirements.md#gql)); the rules behind three behaviours of the features added on 2026-12-13, which the technical specification marks unverified ([TS-20](../technical-spec/query-engine.md#ts-20-binder-planner-and-execution)): a statement without a result before `NEXT` hands on a binding table of one row with no columns; a value query expression with more than one row fails with GQLSTATUS 22000; and the record fields and temporal components of [FR-TYPE-008](functional-requirements.md#types); the meaning of three forms that the ISO BNF insert has and `GQL.g4` has not, which the crate accepts since sprint 14 (rmp #544): `TEMP` before an element variable, `RETURN NO BINDINGS`, and `GROUP LIST` and `GROUP ARRAY`; what `DROP … IF EXISTS` does when an object of another kind has the name (rmp #549); the rules that the [conformance statement](../gql-conformance.md#limits-of-this-statement) lists as the project's own choice; whether the 117 items recorded in [BR-GQL-002](functional-requirements.md#gql) meet the context and any minimum that the Syntax Rules and General Rules set; and the content of minimum conformance ([FR-GQL-001](functional-requirements.md#gql)). The effect of ISO/IEC 39075:2024/Cor 1:2026 is known in part ([FR-GQL-003](functional-requirements.md#gql)).

**Confirmed by the user on 2026-12-26** (sprint 14): the external graph types of `COPY OF '<uri>'` and the trait `GraphTypeResolver` ([ABS-006](application-abstractions.md#abstractions), rmp #588); the order of the status objects and the operation codes of a diagnostic record ([BR-GQL-002](functional-requirements.md#gql) ID017, rmp #591); the adjustment of values by a bulk import into a closed graph ([FR-GQL-004](functional-requirements.md#gql), rmp #557); the failure with 22G0M of several assignments to one property in one row, while between rows the last one stays ([BR-GQL-002](functional-requirements.md#gql) IA017, rmp #441); and the type names of ID091 and IV008 ([BR-GQL-002](functional-requirements.md#gql)).

**Evaluation of ISO/IEC 39075:2024/Cor 1:2026** (2026-12-24, rmp #510; continued 2026-12-25, rmp #529; [FR-GQL-003](functional-requirements.md#gql)). **The evaluation is partial and stays open: the project does not have the text.** What follows comes from public sources, and only the first group is the text of the corrigendum itself. To complete it, the user obtains the document.

- **The document.** Cor 1 was published in July 2026 (stage 60.60, ISO/IEC JTC 1/SC 32) [S67] and has 21 pages [S68]. A reseller's public preview [S69] shows its first changes, up to 4.13.2.5 and the heading of 4.13.2.7. The project gql-proof [S70], which processed the whole document, counts 59 changes: 5 to the grammar, 19 to Conformance Rules and to the rules on claims, and 35 to Syntax Rules, General Rules and prose. It describes some of them. It is a secondary source, and what rests on it alone is marked "secondary".
- **What did not change.** ISO publishes no electronic inserts for Cor 1; on 2026-12-24 those of edition 1 had the SHA-256 sums recorded with the project's copy [S45]. `opengql/grammar` [S4] is still at `16ea71b`, which predates Cor 1, and the later change of `opengql/tck` [S39], `d5f9e88`, does not mention Cor 1. The project's syntax authority therefore does not contain the grammar changes below.

| Change of Cor 1 | Source | Effect on lpg |
|---|---|---|
| 4.2.5.1: new figure of the components of a catalog | [S69] | None |
| 4.2.5.3: a schema may be created with a graph in it only with the new feature GC00, "Automatic graph population" | [S69] | None: a new schema is empty ([BR-GQL-002](functional-requirements.md#gql), IW016) |
| 4.8.4: a failed outcome may return a partial result | [S69] | None: lpg returns the rows before the one that fails, and then the error |
| 4.13.2.3 to 4.13.2.5: definitions of node type label, edge type label and "of a property type" | [S69] | None by themselves; rules that use them are below |
| New optional features GS09, GS17, GS18 and GQ27 cover statements that were mandatory: `SESSION SET SCHEMA`, `SESSION SET GRAPH`, `SESSION CLOSE` and `FINISH`. GV51 is new too; the source does not say what it covers. GV39 has a new name | Secondary [S70] | lpg has the four statements. Its list of features is that of the 2024 insert, with 228 codes; with Cor 1 there are 234, GC00 included. **A claim of conformance to the corrected standard needs the six codes, and GV51 may need code** |
| Minimum conformance needs GC00 or GC04 | Secondary [S70], and Microsoft's documentation [S71] | None: lpg has GC04 |
| `TYPE` becomes a reserved word | Secondary [S70] | **lpg accepts `TYPE` as a name without quotes** (`src/query/lexer/keywords.rs`), as `GQL.g4` does |
| A closed dynamic union names two types or more | Secondary [S70] | **lpg accepts one, `ANY<INT>`** (`src/query/parser/types.rs`), as `GQL.g4` does |
| A relative directory path ends in `/`; the multiset alternation operator is one token | Secondary [S70] | None: lpg reads both so |
| 14.7: each definition of a `LET` sees only the variables from before the statement | Secondary [S70] | None: lpg does so since rmp #448 |
| 18.2: the name of a node type is also its alias | Secondary [S70] | None: the end of an edge type may use either (`Names`, `src/query/binder/catalog.rs`) |
| 14.10 to 14.12, 15.1, 16.8, 18.1, 18.9, 20.7 and 22.17: other Syntax Rules, on aggregates in sort keys and grouping, results of inline calls, labels in patterns over closed graphs, `CASE` and the combination of property types | Secondary [S70], which names the rules and not always their content | Not evaluated |
| The remaining changes, among them those to General Rules and to exception codes of clause 20 | Only counted by [S70] | Not evaluated |

The three effects in bold are to be confirmed against the text before the code changes.

### OQ-006

Spatial types and the standard ([FR-TYPE-002](functional-requirements.md#types)). The spatial behaviour is decided ([FR-TYPE-002](functional-requirements.md#types), [FR-TYPE-004](functional-requirements.md#types), [FR-TYPE-005](functional-requirements.md#types)). How the extension is expressed without new syntax ([BR-GQL-001](functional-requirements.md#gql)) was decided on 2026-10-08 (user decision: "Valores + CALL"): points enter and leave only as values, through parameters, properties and results, and the constructor, the distance and the distance-within searches that use the point index are built-in procedures invoked with `CALL`: `point`, `point.distance`, `point.nodesWithinDistance` and `point.edgesWithinDistance` ([FR-TYPE-002](functional-requirements.md#types)). Whether Point2D and Point3D conflict with, or are covered by, ISO/IEC 39075:2024 remains to be verified against the norm. The ISO features insert lists no spatial feature [S45].

## Closed

### OQ-002

Deadlock handling. Closed 2026-09-24: deadlocks are detected and the requesting transaction that closes the cycle is aborted ([FR-TX-005](functional-requirements.md#transactions), [FR-TX-007](functional-requirements.md#transactions)).

### OQ-003

Bulk import and export formats. Closed 2026-09-24 ([FR-IMP-001](functional-requirements.md#import-and-export) to [FR-IMP-005](functional-requirements.md#import-and-export)); the format-scope matrix was closed under [OQ-017](#oq-017).

### OQ-004

Graph-algorithm scope and phases. Closed 2026-09-24: the inventory is reduced to the entries that Neo4j Graph Data Science, Memgraph MAGE, petgraph or graphalgs provide, and the whole inventory ships in the first release ([FR-ALG-001](functional-requirements.md#graph-algorithms) to [FR-ALG-005](functional-requirements.md#graph-algorithms), [graph-algorithms.md](graph-algorithms.md), [NFR-REL-004](non-functional-requirements.md#release)).

### OQ-007

Clock abstraction. Closed 2026-09-24: no clock abstraction; the crate reads the operating-system clock ([FR-TYPE-006](functional-requirements.md#types)).

### OQ-008

Time-zone data source. Closed 2026-09-24: the crate reads the operating system's IANA time-zone data ([FR-TYPE-007](functional-requirements.md#types)). Updated 2026-10-08 (user decision): the crate still reads the time-zone rules from the operating system, but the zone-name links come from a fixed table built into the crate and tied to the format version, so that index keys keep matching after a `tzdata` upgrade or a restore on another host ([FR-TYPE-007](functional-requirements.md#types)).

### OQ-009

Procedure and function registration. Closed 2026-09-24: the interface is the abstraction [ABS-005](application-abstractions.md#abstractions) ([FR-PROC-001](functional-requirements.md#procedures-and-functions) to [FR-PROC-003](functional-requirements.md#procedures-and-functions)).

### OQ-010

Serializable isolation with non-blocking reads. Closed 2026-09-24: a serializable transaction may fail with a serialisation-failure GQLSTATUS error and the application decides whether to retry ([FR-TX-006](functional-requirements.md#transactions), [FR-TX-008](functional-requirements.md#transactions), [BR-TX-001](functional-requirements.md#transactions)). On 2026-09-24 the user also decided that serializable isolation is enforced by validating the read sets of read-write transactions at commit ([FR-TX-009](functional-requirements.md#transactions)); read-only transactions are not validated ([FR-TX-010](functional-requirements.md#transactions)).

### OQ-011

Bolt `db` field. Closed 2026-09-24 ([FR-BOLT-007](functional-requirements.md#bolt)).

### OQ-012

GQL-over-Bolt mapping. Closed 2026-09-24 ([FR-BOLT-004](functional-requirements.md#bolt), [FR-BOLT-007](functional-requirements.md#bolt), [FR-BOLT-009](functional-requirements.md#bolt), [FR-BOLT-014](functional-requirements.md#bolt) to [FR-BOLT-018](functional-requirements.md#bolt), [FR-BOLT-021](functional-requirements.md#bolt)).

### OQ-013

Second-process access. Closed 2026-09-24: detected and refused ([FR-DB-006](functional-requirements.md#database-lifecycle)).

### OQ-014

Corruption detected while open. Closed 2026-09-24: the operation fails and the database becomes unusable until reopened ([FR-REC-005](functional-requirements.md#recovery)).

### OQ-015

GQL delivery phases. Closed 2026-09-24: the first release delivers minimum conformance, version 1.0 full conformance, and optional features are ordered by support in Neo4j and Memgraph ([FR-GQL-006](functional-requirements.md#gql), [NFR-REL-004](non-functional-requirements.md#release), [NFR-REL-005](non-functional-requirements.md#release)). The concrete feature list depends on [OQ-005](#oq-005).

### OQ-016

Names and result columns of the built-in procedures. Closed 2026-09-24: they follow the Neo4j `SHOW` commands ([FR-PROC-004](functional-requirements.md#procedures-and-functions)).

### OQ-017

Export formats per scope. Closed 2026-09-24 ([FR-IMP-003](functional-requirements.md#import-and-export)).

### OQ-018

Algorithm procedure names. Closed 2026-10-02: GDS names in the GDS namespace where GDS provides the entry, MAGE names where only MAGE provides it ([FR-ALG-007](functional-requirements.md#graph-algorithms)); the remaining entries moved to [OQ-020](#oq-020).

### OQ-019

Fast initial load and the rest of the database. Closed 2026-10-02: writers to the graph wait, existing indexes and constraints are built after the load, and a backup requested during the load fails ([FR-IMP-002](functional-requirements.md#import-and-export), [FR-OPS-001](functional-requirements.md#operations)).

### OQ-020

Names of the algorithm procedures that neither GDS nor MAGE provides. Closed 2026-10-02: the `gds.` namespace and a camelCase name derived from the source function or algorithm name ([FR-ALG-007](functional-requirements.md#graph-algorithms), [Derived procedure names](graph-algorithms.md#derived-procedure-names)).
