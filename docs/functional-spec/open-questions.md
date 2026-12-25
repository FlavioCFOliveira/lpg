---
title: Open questions
status: draft
last-reviewed: 2026-12-13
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

GQL implementation-defined choices, rules and corrigendum ([FR-GQL-001](functional-requirements.md#gql)). The ISO/IEC 39075:2024 text is not available to the project (user decision 2026-10-02). The authority for GQL syntax is opengql/grammar [S4] ([NFR-VER-002](non-functional-requirements.md#verification)); against it are verified the shape of a procedure call and the identifier characters ([FR-PROC-004](functional-requirements.md#procedures-and-functions)), dotted procedure references ([FR-ALG-007](functional-requirements.md#graph-algorithms)) and the absence of a directory-creation statement ([FR-CAT-005](functional-requirements.md#catalog)). The ISO electronic inserts [S45] are a supplementary source; against them are verified the feature identifiers GG01, GG02, GG03 ([FR-GQL-004](functional-requirements.md#gql)), GV39, GV40, GV41 ([FR-TYPE-001](functional-requirements.md#types)), GP18 ([FR-CAT-004](functional-requirements.md#catalog)) and the other identifiers of the supported feature set ([FR-GQL-002](functional-requirements.md#gql)), the conditions 25G01, 2D000 and 08000 ([FR-GQL-005](functional-requirements.md#gql)), the list of optional features ([FR-GQL-001](functional-requirements.md#gql), [FR-GQL-006](functional-requirements.md#gql)), the syntax-error code 42001 ([BR-GQL-001](functional-requirements.md#gql)), the absence of a serialisation-failure condition ([FR-TX-008](functional-requirements.md#transactions)) and the list of 117 implementation-defined items ([BR-GQL-002](functional-requirements.md#gql)). opengql/grammar, opengql/tck and the inserts are the provisional authority; every requirement that depends on the standard's Syntax Rules, General Rules or Conformance Rules is marked "provisional (OQ-005)", and the text may be obtained later. The provisional supported feature set was approved on 2026-10-08 (user decision: "Seis + as exigidas", then "Só GG03"): the mandatory surface plus GC01, GC04, GD01, GG01, GG02, GG03, GP04, GP18, GQ01, GT01, GT03, GV39, GV40 and GV41. [FR-GQL-002](functional-requirements.md#gql) records it with the reasons, and records the features added since: on 2026-12-13 the set holds 44 optional features. It rests on gql-compat's placement rule [S55], not on the Conformance Rules: a construct that gql-compat places under an optional feature is unavailable until that feature is supported. On that reading, the edge patterns `<-[ ]-` and `-[ ]-` need G043; `DELETE` needs GD03 or GD04; `SET` and `REMOVE` of a label need GD02; list literals need GV50; and the literal `1.5` needs GL04, while `1.5e0` is accepted ([anchors.tsv](../evidence/planning/round-s/anchors.tsv) names the gql-compat case behind each). G043, GD02, GD04 and GV50 have been supported since 2026-12-13; GL04 is not supported. Open until then: whether the implementation-defined subclass 25N11 chosen for the serialisation failure is permitted ([FR-TX-008](functional-requirements.md#transactions)); how the standard resolves the built-in, point and algorithm procedure names and the names of registered functions ([FR-API-006](functional-requirements.md#api), [FR-PROC-004](functional-requirements.md#procedures-and-functions), [FR-TYPE-002](functional-requirements.md#types), [FR-ALG-007](functional-requirements.md#graph-algorithms)); whether the placement rule of the supported feature set matches the Conformance Rules ([FR-GQL-002](functional-requirements.md#gql)); whether a sort key that is not a result column, as in an `ORDER BY` statement before `RETURN`, needs feature GQ14, "Complex expressions in sort keys" [S45], as the crate's feature gates treat it (technical specification [TS-20](../technical-spec/query-engine.md#ts-20-binder-planner-and-execution)), or belongs to the mandatory surface, as gql-compat [S55] classes its case `mandatory/query/order-by-as-a-statement` ([FR-GQL-002](functional-requirements.md#gql)); this point is unverified, because the ISO/IEC 39075 text that would decide it is not available; the rules behind four behaviours of the features added on 2026-12-13, which the technical specification marks unverified ([TS-20](../technical-spec/query-engine.md#ts-20-binder-planner-and-execution)): a statement without a result before `NEXT` hands on a binding table of one row with no columns; the definitions of one `LET` are bound in order, so a later one may read an earlier one; a value query expression with more than one row fails with GQLSTATUS 22000; and the record fields and temporal components of [FR-TYPE-008](functional-requirements.md#types); the 12 implementation-defined items not yet decided, 10 that the supported feature set does not reach and IA012 and IA025, and ID004 for records ([BR-GQL-002](functional-requirements.md#gql)); whether the 105 items decided on 2026-10-07, 2026-10-08 and 2026-12-13 and recorded in BR-GQL-002 meet the context and any minimum that the Syntax Rules and General Rules set; and the content of minimum conformance ([FR-GQL-001](functional-requirements.md#gql)). The effect of ISO/IEC 39075:2024/Cor 1:2026 is also unverified ([FR-GQL-003](functional-requirements.md#gql)).

**Evaluation of ISO/IEC 39075:2024/Cor 1:2026** (2026-12-24, rmp #510; [FR-GQL-003](functional-requirements.md#gql)). **The content of the corrigendum could not be evaluated**: no public source used here states what it changes, and the project has neither its text nor that of the standard. The public sources show no change that lpg must follow.

- **The document.** Cor 1 was published on 2026-07-31 (stage 60.60, ISO/IEC JTC 1/SC 32) [S67]; a reseller's catalogue gives it 21 pages [S68]. Neither describes the changes. ISO's own page [S66] refused the automated request (HTTP 403), so the facts come from these two catalogues. [S67] also lists a next edition, ISO/IEC CD 39075, in development; it is not published.
- **Electronic inserts.** ISO publishes none for Cor 1 at the address of the inserts of edition 1. The six files of edition 1 are unchanged: their SHA-256 sums equal those recorded with the project's copy [S45].
- **opengql/grammar** [S4]. `main` is still the project's commit `16ea71b` (2025-06-17), so the syntax authority has not changed. The branch `draft-2027` follows a draft of the next edition and the branch `statement-fix` is an open proposal; neither claims to apply Cor 1. A maintainer wrote on 2026-03-06, before Cor 1 was published, that `main` already holds "a couple of bug fixes" made to the original release (issue 34); whether Cor 1 contains them is not stated.
- **opengql/tck** [S39]. One change after the project's commit `e0700a7`: `682569c` (2026-10-06, merged as `d5f9e88`) corrects three scenarios and adds a catalog file. It repairs the test files and does not mention Cor 1. It affects the copy that lpg runs, not lpg's behaviour; the copy is at `d5f9e88` since rmp #522.
- **Not evaluated, for lack of the text**: every change that Cor 1 makes to the Syntax Rules, General Rules, Conformance Rules, features, conditions and implementation-defined items, and so its effect on lpg. No backlog task results from the content of Cor 1. The evaluation is to be repeated when the text becomes available, or when the grammar, the inserts or the TCK state that they apply Cor 1.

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
