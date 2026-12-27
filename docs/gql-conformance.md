---
title: GQL conformance statement
status: draft
related:
  - supported-features.md
  - functional-spec/functional-requirements.md
  - functional-spec/open-questions.md
  - technical-spec/quality-and-testing.md
---

# GQL conformance statement

This document states how `lpg` conforms to ISO/IEC 39075:2024, *Database languages — GQL*: the features it supports, and what it does where the standard leaves the choice to the implementation. "Limits of this statement", at the end, says what the statement does not prove.

## Edition

The statement is about ISO/IEC 39075:2024, edition 1, and makes **no claim for Technical Corrigendum 1** (ISO/IEC 39075:2024/Cor 1:2026). The text of the corrigendum was not available to the project. What it changes is known only in part, from a public preview of its first pages, from the project [gql-proof](https://github.com/hydra-db/gql-proof), whose authors read the document, and from Microsoft's documentation. For each change known, `lpg` does what the open-source GQL projects do where they agree, and otherwise keeps the behaviour of the 2024 edition. [OQ-005](functional-spec/open-questions.md#oq-005) lists every change with its source, the projects compared and what `lpg` does.

- **`lpg` does what the corrigendum asks**, by these sources, on these points:
  - it supports GC04, one of the two features of which minimum conformance needs one;
  - a relative directory path ends in `/`, and `|+|` is one token;
  - each definition of a `LET` sees only the variables from before the statement;
  - the name of a node type is also its alias;
  - a grouping key holds no aggregate;
  - an inline call whose body has no result adds no column, and a column of an inline call may not have the name of a variable of the row.
- **`lpg` keeps the 2024 edition** on these points, as the projects compared do or because they differ:
  - `TYPE` is a name without quotes; with the corrigendum it is a reserved word;
  - a closed dynamic union may name one type, `ANY<INT>`; with the corrigendum it names two or more;
  - a sort key of a `RETURN` may hold an aggregate also when no item does;
  - a label that a closed graph type does not have is no error in a pattern: it matches nothing.
- **Six optional features are new in the corrigendum** and are not among the 228 below: GC00, GS09, GS17, GS18, GQ27 and GV51. `lpg` has the statements that four of them cover, `SESSION SET SCHEMA` (GS09), `SESSION SET GRAPH` (GS17), `SESSION CLOSE` (GS18) and `FINISH` (GQ27), which are mandatory in the 2024 edition. It does not have GC00, "Automatic graph population": a new schema is empty. What GV51 covers is not known to the project.
- **The other changes are not known**, among them those to General Rules and to exception codes.

## Minimum conformance

`lpg` supports the mandatory language, which this project takes to be every construct of the opengql/grammar `GQL.g4` @ `16ea71b` that no optional feature covers. The scenarios of [`tests/tck/`](../tests/tck/README.md) that apply to it run in the test suite: those of gql-compat, of opengql/tck and of the openCypher TCK. [`selection.tsv`](../tests/tck/selection.tsv) lists each scenario, and marks those that do not apply.

## Optional features

`lpg` supports the 228 optional features of the ISO features insert. For each one, the table names the scenarios or the tests that prove it, and the categories of the benchmark suite [`algs/gql/`](../tools/lpg-bench/algs/gql/) that measure it, or the reason why there is none. A name that starts with `test:` is a test in `src/`; the others are scenarios of `tests/tck/`.

<!-- Generated from tests/features/coverage.tsv by the test
     `query::features::statement_tests::the_features_are_those_of_the_coverage_table`.
     Do not edit the table by hand: rerun it with LPG_UPDATE_STATEMENT=1. -->
<!-- features -->
| Feature | Description | Tests | Benchmark |
|---|---|---|---|
| G002 | Different-edges match mode | `gql-compat:optional/g002/different-edges-match-mode`; `gql-compat:optional/g002/different-edge-bindings-match-mode` | `G002_DifferentEdges` |
| G003 | Explicit REPEATABLE ELEMENTS keyword | `gql-compat:optional/g003/repeatable-elements-match-mode`; `gql-compat:optional/g003/repeatable-element-bindings-match-mode` | `G003_RepeatableElements` |
| G004 | Path variables | `gql-compat:optional/g004/path-variable`; `gql-compat:optional/g004/path-variable-in-a-yield-clause`; `opencypher:clauses/match/Match1.feature:Scenario Outline: [8] Fail when a path has the same variable in a preceding MATCH` | `G004_PathVariable` |
| G005 | Path search prefix in a path pattern | `gql-compat:optional/g015/all-path-search`; `gql-compat:optional/g005/path-search-prefix-on-a-pattern` | None: the form of a pattern that other categories measure: the plan is the same |
| G006 | Graph pattern KEEP clause: path mode prefix | `gql-compat:optional/g006/keep-path-mode-prefix` | `G006_KeepMode` |
| G007 | Graph pattern KEEP clause: path search prefix | `gql-compat:optional/g007/keep-path-search-prefix`; `gql-compat:optional/g007/keep-reaches-every-pattern` | `G007_KeepSearch` |
| G010 | Explicit WALK keyword | `gql-compat:optional/g010/walk-path-mode`; `gql-compat:optional/g014/explicit-paths-keyword` | `G010_Walk` |
| G011 | Advanced path modes: TRAIL | `gql-compat:optional/g049/parenthesized-path-mode-prefix`; `gql-compat:optional/g011/trail-path-mode` | `G011_Trail` |
| G012 | Advanced path modes: SIMPLE | `gql-compat:optional/g012/simple-path-mode` | `G012_Simple` |
| G013 | Advanced path modes: ACYCLIC | `gql-compat:optional/g013/acyclic-path-mode`; `gql-compat:optional/g006/keep-path-mode-prefix` | `G013_Acyclic` |
| G014 | Explicit PATH/PATHS keywords | `gql-compat:optional/g014/explicit-paths-keyword`; `gql-compat:optional/g015/all-path-search-over-several-lengths` | None: the form of a pattern that other categories measure: the plan is the same |
| G015 | All path search: explicit ALL keyword | `gql-compat:optional/g015/all-path-search`; `gql-compat:optional/g015/all-path-search-over-several-lengths` | `G015_All` |
| G016 | Any path search | `gql-compat:optional/g016/any-path-search`; `gql-compat:optional/g016/any-path-search-counted` | `G016_Any`; `G016_AnyTwo` |
| G017 | All shortest path search | `gql-compat:optional/g017/all-shortest-path-search` | `G017_AllShortest` |
| G018 | Any shortest path search | `gql-compat:optional/g005/path-search-prefix-on-a-pattern`; `gql-compat:optional/g018/any-shortest-path-search` | `G018_AnyShortest` |
| G019 | Counted shortest path search | `gql-compat:condition/22g0f/zero-paths-requested`; `gql-compat:optional/g019/counted-shortest-path-search` | `G019_ShortestThree` |
| G020 | Counted shortest group search | `gql-compat:optional/g020/counted-shortest-group-search`; `gql-compat:optional/g007/keep-path-search-prefix` | `G020_ShortestGroups` |
| G030 | Path multiset alternation | `gql-compat:optional/g030/path-multiset-alternation`; `gql-compat:optional/g080/simplified-contents-multiset-alternation` | `G030_MultisetAlternation` |
| G031 | Path multiset alternation: variable length path operands | `gql-compat:optional/g031/multiset-alternation-of-variable-length-operands` | `G031_MultisetQuantified` |
| G032 | Path pattern union | `gql-compat:optional/g032/path-pattern-union`; `gql-compat:optional/g080/simplified-contents-union` | `G032_PathUnion` |
| G033 | Path pattern union: variable length path operands | `gql-compat:optional/g033/path-union-of-variable-length-operands` | `G033_PathUnionQuantified` |
| G035 | Quantified paths | `gql-compat:optional/g035/quantified-path`; `gql-compat:optional/ge09/horizontal-aggregation` | `G035_QuantifiedPath` |
| G036 | Quantified edges | `gql-compat:optional/g036/quantified-edge-fixed`; `gql-compat:optional/g061/quantified-edge-unbounded` | `G036_QuantifiedEdge` |
| G037 | Questioned paths | `gql-compat:optional/g037/questioned-path`; `gql-compat:optional/g080/simplified-contents-questioned` | `G037_QuestionedPath` |
| G038 | Parenthesized path pattern expression | `gql-compat:optional/g038/parenthesized-path-pattern`; `gql-compat:optional/g037/questioned-path` | None: the form of a pattern that other categories measure: the plan is the same |
| G039 | Simplified path pattern expression: full defaulting | `gql-compat:optional/g039/simplified-defaulting-left-or-right`; `gql-compat:optional/g039/simplified-pattern-full-defaulting` | `G039_SimplifiedDefault` |
| G041 | Non-local element pattern predicates | `gql-compat:optional/g041/non-local-element-predicate` | `G041_NonLocalPredicate` |
| G043 | Complete full edge patterns | `gql-compat:optional/g043/full-edge-pointing-left`; `gql-compat:optional/g043/full-edge-any-direction`; `opencypher:clauses/match/Match1.feature:Scenario Outline: [7] Fail when a relationship has the same variable in a preceding MATCH` | `G043_FullEdge` |
| G044 | Basic abbreviated edge patterns | `gql-compat:optional/g044/abbreviated-edge-right`; `gql-compat:optional/g044/abbreviated-edge-left` | `G044_AbbreviatedEdge` |
| G045 | Complete abbreviated edge patterns | `gql-compat:optional/g045/abbreviated-edge-left-or-right`; `gql-compat:optional/g045/abbreviated-edge-any-direction` | `G045_CompleteAbbreviated` |
| G046 | Relaxed topological consistency: adjacent vertex patterns | `gql-compat:optional/g046/adjacent-vertex-patterns` | `G046_AdjacentNodes` |
| G047 | Relaxed topological consistency: concise edge patterns | `gql-compat:optional/g047/concise-edge-patterns` | `G047_ConciseEdges` |
| G048 | Parenthesized path pattern: subpath variable declaration | `gql-compat:optional/g048/subpath-variable-declaration` | `G048_SubpathVariable` |
| G049 | Parenthesized path pattern: path mode prefix | `gql-compat:optional/g049/parenthesized-path-mode-prefix` | `G049_InnerMode` |
| G050 | Parenthesized path pattern: WHERE clause | `gql-compat:optional/g050/parenthesized-where-clause`; `gql-compat:optional/g051/parenthesized-non-local-predicate` | `G050_InnerPredicate` |
| G051 | Parenthesized path pattern: non-local predicates | `gql-compat:optional/g051/parenthesized-non-local-predicate` | `G051_InnerNonLocal` |
| G060 | Bounded graph pattern quantifiers | `gql-compat:optional/g036/quantified-edge-fixed`; `gql-compat:optional/g060/quantified-edge-bounded` | None: the bounds of the quantifiers of G035 to G037, G010 to G020 |
| G061 | Unbounded graph pattern quantifiers | `gql-compat:optional/g061/quantified-edge-unbounded`; `gql-compat:optional/g011/trail-path-mode` | None: the bounds of the quantifiers of G035 to G037, G010 to G020 |
| G074 | Label expression: wildcard label | `gql-compat:optional/g074/wildcard-label` | `G074_WildcardLabel` |
| G080 | Simplified path pattern expression: basic defaulting | `gql-compat:optional/g080/simplified-defaulting-left`; `gql-compat:optional/g080/simplified-path-pattern` | `G080_Simplified` |
| G081 | Simplified path pattern expression: full overrides | `gql-compat:optional/g081/simplified-pattern-full-override`; `gql-compat:optional/g081/simplified-override-left-or-right` | `G081_SimplifiedOverrides` |
| G082 | Simplified path pattern expression: basic overrides | `gql-compat:optional/g082/simplified-pattern-basic-override` | None: the form of a pattern that other categories measure: the plan is the same |
| G100 | ELEMENT_ID function | `gql-compat:optional/g100/element-id` | `G100_ElementId` |
| G110 | IS DIRECTED predicate | `gql-compat:optional/g110/is-directed-predicate` | `G110_IsDirected` |
| G111 | IS LABELED predicate | `gql-compat:optional/g111/is-labeled-predicate`; `gql-compat:optional/g111/labeled-predicate-written-with-a-colon`; `opencypher:clauses/delete/Delete1.feature:Scenario: [8] Failing when deleting a label` | `G111_IsLabeled`; `G111_LabelDisjunction` |
| G112 | IS SOURCE and IS DESTINATION predicate | `gql-compat:optional/g112/is-source-of-predicate`; `gql-compat:optional/g112/is-destination-of-predicate` | `G112_IsSource` |
| G113 | ALL_DIFFERENT predicate | `gql-compat:optional/g113/all-different-predicate` | `G113_AllDifferent` |
| G114 | SAME predicate | `gql-compat:optional/g114/same-predicate` | `G114_Same` |
| G115 | PROPERTY_EXISTS predicate | `gql-compat:optional/g115/property-exists-predicate` | `G115_PropertyExists` |
| GA01 | IEEE 754 floating point operations | `gql-compat:optional/ga01/binary-floating-point-arithmetic` | None: no work of its own: GF01 and GF02 measure the operations |
| GA03 | Explicit ordering of nulls | `gql-compat:optional/ga03/nulls-first`; `gql-compat:optional/ga03/nulls-last` | `GA03_NullsFirst` |
| GA04 | Universal comparison | `gql-compat:optional/ga04/comparing-values-of-different-types` | `GA04_UniversalComparison` |
| GA05 | Cast specification | `gql-compat:optional/ga05/cast-string-to-integer`; `gql-compat:optional/ga05/cast-integer-to-string` | `GA05_CastDate`; `GA05_CastToString` |
| GA06 | Value type predicate | `gql-compat:optional/ga06/value-type-predicate`; `gql-compat:optional/ga06/node-reference-value-type` | `GA06_IsTyped` |
| GA07 | Ordering by discarded binding variables | `gql-compat:optional/ga07/order-by-discarded-variable` | `GA07_DiscardedSortKey` |
| GA08 | GQL-status objects with diagnostic records | `gql-compat:condition/42002/diagnostic-record-names-the-subject`; `gql-compat:condition/42001/diagnostic-record-points-at-the-place` | `GA08_SkippedNulls` |
| GA09 | Comparison of paths | `gql-compat:optional/ga09/comparing-two-paths`; `gql-compat:optional/ge06/path-value-construction` | `GA09_PathOrder` |
| GB01 | Long identifiers | `gql-compat:optional/gb01/long-identifier` | `GB01_LongIdentifiers` |
| GB02 | Double minus sign comments | `gql-compat:optional/gb02/double-minus-comment` | None: the comments of GB03, with another start |
| GB03 | Double solidus comments | `gql-compat:optional/gb03/double-solidus-comment` | `GB03_Comments` |
| GC01 | Graph schema management | `gql-compat:optional/gc01/create-schema`; `gql-compat:optional/gc01/create-schema-under-another-schema`; `opengql-tck:Debug.feature:Scenario: [4] Raise error condition creating a schema whose name identifies a directory` | `GC01_CreateSchema`; `GC01_DropSchema` |
| GC02 | Graph schema management: IF [ NOT ] EXISTS | `gql-compat:optional/gc02/create-schema-if-not-exists`; `opengql-tck:statements/catalog-modifying/drop/drop1.feature:Scenario: [7] Drop a schema, if exists` | `GC02_CreateSchemaAgain` |
| GC03 | Graph type: IF [ NOT ] EXISTS | `gql-compat:condition/01g04/dropping-a-graph-type-that-is-not-there`; `gql-compat:optional/gc03/create-graph-type-if-not-exists` | `GC03_CreateGraphType`; `GC03_DropGraphType` |
| GC04 | Graph management | `gql-compat:optional/gc04/create-graph`; `gql-compat:optional/gc04/create-property-graph-keyword`; `opengql-tck:statements/catalog-modifying/create/graphs/Create2.feature:Scenario: [1] Create an open graph` | `GC04_CreateGraph`; `GC04_DropGraph` |
| GC05 | Graph management: IF [ NOT ] EXISTS | `gql-compat:condition/01g03/dropping-a-graph-that-is-not-there`; `gql-compat:optional/gc05/create-graph-if-not-exists` | `GC05_CreateGraphAgain` |
| GD01 | Updatable graphs | `gql-compat:mandatory/query/match-node-by-label`; `gql-compat:mandatory/query/match-second-label`; `opengql-tck:expressions/boolean/Boolean4.feature:Scenario: [3] NOT and false`; `opencypher:expressions/existentialSubqueries/ExistentialSubquery2.feature:Scenario: [3] Full existential subquery with update clause should fail` | `GD01_InsertInTransaction` |
| GD02 | Graph label set changes | `gql-compat:optional/gd02/set-label`; `gql-compat:optional/gd02/remove-label`; `opencypher:clauses/set/Set3.feature:Scenario: [8] Ignore null when setting label` | None: a write of elements: `algs/engine` and `algs/ldbc-snb` measure the writes |
| GD03 | DELETE statement: subquery support | `gql-compat:optional/gd03/delete-item-is-a-subquery` | None: a write of elements: `algs/engine` and `algs/ldbc-snb` measure the writes |
| GD04 | DELETE statement: simple expression support | `gql-compat:optional/gd04/delete-node`; `gql-compat:optional/gd04/detach-delete-node` | None: a write of elements: `algs/engine` and `algs/ldbc-snb` measure the writes |
| GE01 | Graph reference value expressions | `gql-compat:optional/ge01/graph-value-written-with-graph` | None: resolved once for a statement: GQ01 and GP12 measure the use of a graph |
| GE02 | Binding table reference value expressions | `gql-compat:optional/ge02/binding-table-value-from-a-subquery` | `GE02_BindingTableValue`; `GE02_SpilledTable` |
| GE03 | Let-binding of variables in expressions | `gql-compat:optional/ge03/let-value-expression` | `GE03_LetInExpression` |
| GE04 | Graph parameters | `gql-compat:optional/ge04/graph-parameter` | None: resolved once for a statement: GQ01 and GP12 measure the use of a graph |
| GE05 | Binding table parameters | `test:api::tests::values::references::graph_and_table_parameters` | None: the table of GE02, given by the caller |
| GE06 | Path value construction | `gql-compat:condition/22g0z/path-whose-edge-joins-other-nodes`; `gql-compat:optional/ge06/path-value-construction` | `GE06_PathConstruction` |
| GE07 | Boolean XOR | `gql-compat:optional/ge07/boolean-xor`; `opengql-tck:expressions/boolean/Boolean3.feature:Scenario: [1] Exclusive disjunction of two truth values`; `opencypher:expressions/precedence/Precedence1.feature:Scenario: [1] Exclusive disjunction takes precedence over inclusive disjunction` | `GE07_Xor` |
| GE08 | Reference parameters | `gql-compat:optional/ge04/graph-parameter` | None: resolved once for a statement: GQ01 and GP12 measure the use of a graph |
| GE09 | Horizontal aggregation | `gql-compat:optional/ge09/horizontal-aggregation` | `GE09_HorizontalAggregation` |
| GF01 | Enhanced numeric functions | `gql-compat:optional/gf01/floor-ceiling-absolute`; `gql-compat:condition/22012/modulus-by-zero`; `opencypher:expressions/mathematical/Mathematical11.feature:Scenario: [1] Absolute function` | `GF01_DeepParentheses`; `GF01_LongSum`; `GF01_Numeric`; `GF01_PowerAndRoot` |
| GF02 | Trigonometric functions | `gql-compat:optional/gf02/trigonometric-functions` | `GF02_Trigonometric` |
| GF03 | Logarithmic functions | `gql-compat:optional/gf03/logarithmic-functions`; `gql-compat:condition/2201e/logarithm-of-zero` | `GF03_Logarithmic` |
| GF04 | Enhanced path functions | `gql-compat:optional/gf04/path-length-function`; `gql-compat:optional/g004/path-value-concatenation` | `GF04_PathElements` |
| GF05 | Multi-character TRIM function | `gql-compat:optional/gf05/multi-character-trim` | `GF05_MultiCharacterTrim` |
| GF06 | Explicit TRIM function | `gql-compat:optional/gf06/explicit-trim`; `gql-compat:condition/22027/trim-with-two-characters` | `GF06_ExplicitTrim` |
| GF07 | Byte string TRIM function | `gql-compat:optional/gf07/byte-string-trim` | `GF07_ByteTrim` |
| GF10 | Advanced aggregate functions: general set functions | `gql-compat:optional/gf10/collect-list` | `GF10_CollectList`; `GF10_StandardDeviation` |
| GF11 | Advanced aggregate functions: binary set functions | `gql-compat:optional/gf11/percentile-disc` | `GF11_Percentiles` |
| GF12 | CARDINALITY function | `gql-compat:optional/gf10/collect-list`; `gql-compat:optional/gf12/cardinality-of-list-property` | `GF12_Cardinality` |
| GF13 | SIZE function | `gql-compat:optional/gf13/size-of-list-property`; `gql-compat:optional/gf04/elements-function`; `opencypher:expressions/list/List6.feature:Scenario: [1] Return list size` | `GF13_Size` |
| GF20 | Aggregate functions in sort keys | `gql-compat:optional/gf20/aggregate-in-a-sort-key` | `GF20_AggregateSortKey` |
| GG01 | Graph with an open graph type | `gql-compat:optional/gc04/create-graph`; `gql-compat:optional/gc04/create-property-graph-keyword`; `opengql-tck:statements/catalog-modifying/create/graphs/Create2.feature:Scenario: [1] Create an open graph` | None: resolved once for a statement: GQ01 and GP12 measure the use of a graph |
| GG02 | Graph with a closed graph type | `gql-compat:optional/gg03/graph-type-inline`; `gql-compat:optional/gg03/graph-typed-by-a-reference`; `opengql-tck:statements/catalog-modifying/create/graphs/Create2.feature:Scenario: [3] Create an closed graph from an inline graph type specification` | `GG02_CreateClosedGraph`; `GG02_DropClosedGraph`; `GG02_InsertInClosedGraph` |
| GG03 | Graph type inline specification | `gql-compat:optional/gg03/graph-type-copied-from-another`; `gql-compat:optional/gg03/graph-type-inline`; `opengql-tck:statements/catalog-modifying/drop/drop1.feature:Scenario: [5] Raise error condition dropping a schema whose name identifies a graph type` | `GG03_DropInline`; `GG03_InlineType` |
| GG04 | Graph type like a graph | `gql-compat:optional/gg04/graph-type-like-a-graph`; `opengql-tck:statements/catalog-modifying/create/graphs/Create2.feature:Scenario: [4] Create an closed graph like another graph` | `GG04_CreateGraphLike`; `GG04_DropGraphLike` |
| GG05 | Graph from a graph source | `gql-compat:optional/gg05/graph-as-copy-of`; `gql-compat:optional/gg05/graph-as-copy-of-holds-the-rows`; `opengql-tck:statements/catalog-modifying/create/graphs/Create2.feature:Scenario: [5] Create an open graph, copying an existing open graph` | `GG05_CopyGraph`; `GG05_DropCopy`; `GG05_ReadCopy` |
| GG20 | Explicit element type names | `gql-compat:optional/gg20/named-element-types`; `gql-compat:optional/gg20/named-edge-type-written-right-to-left` | None: a rule checked when a graph type is made: GC03 and GG02 measure its creation and use |
| GG21 | Explicit element type key label sets | `gql-compat:optional/gg21/explicit-key-label-set`; `gql-compat:optional/gg25/two-edge-types-with-one-key-label`; `opengql-tck:statements/catalog-modifying/create/graph-types/Create2.feature:Scenario: [3] Create a single node type key label set, cardinality 1, node type labels, cardinality 0` | None: a rule checked when a graph type is made: GC03 and GG02 measure its creation and use |
| GG22 | Element type key label set inference | `gql-compat:optional/gg22/inferred-key-label-set`; `gql-compat:optional/gg22/edge-type-with-property-types` | None: a rule checked when a graph type is made: GC03 and GG02 measure its creation and use |
| GG23 | Optional element type key label sets | `gql-compat:optional/gg22/inferred-key-label-set`; `gql-compat:optional/gg22/edge-type-with-property-types`; `opengql-tck:statements/catalog-modifying/create/graph-types/Create1.feature:Scenario: [1] Create a single node type with one label` | None: a rule checked when a graph type is made: GC03 and GG02 measure its creation and use |
| GG24 | Relaxed structural consistency | `gql-compat:optional/gg24/two-node-types-with-one-label` | None: a rule checked when a graph type is made: GC03 and GG02 measure its creation and use |
| GG25 | Relaxed key label set uniqueness for edge types | `gql-compat:optional/gg25/two-edge-types-with-one-key-label` | None: a rule checked when a graph type is made: GC03 and GG02 measure its creation and use |
| GG26 | Relaxed property value type consistency | `gql-compat:optional/gg26/one-property-name-two-types` | None: a rule checked when a graph type is made: GC03 and GG02 measure its creation and use |
| GH01 | External object references | `test:api::tests::external::the_application_gives_the_type` | None: its time is that of the application, which answers for the object |
| GH02 | Undirected edge patterns | `gql-compat:optional/gh02/undirected-edge-pattern`; `gql-compat:optional/gd01/insert-undirected-edge` | `GH02_UndirectedEdges` |
| GL01 | Hexadecimal literals | `gql-compat:optional/gl01/hexadecimal-literal`; `opencypher:expressions/literals/Literals3.feature:Scenario: [1] Return a short positive hexadecimal integer` | None: the spelling of a literal, which GL05 measures |
| GL02 | Octal literals | `gql-compat:optional/gl02/octal-literal`; `opencypher:expressions/literals/Literals4.feature:Scenario: [1] Return a short positive octal integer` | None: the spelling of a literal, which GL05 measures |
| GL03 | Binary literals | `gql-compat:optional/gl03/binary-literal` | None: the spelling of a literal, which GL05 measures |
| GL04 | Exact number in common notation without suffix | `gql-compat:optional/gl04/exact-number-without-suffix`; `gql-compat:optional/gv20/float16`; `opengql-tck:expressions/boolean/Boolean1.feature:Scenario Outline: [8] Fail on conjunction of at least one non-booleans`; `opencypher:expressions/literals/Literals5.feature:Scenario: [1] Return a short positive float` | None: the spelling of a literal, which GL05 measures |
| GL05 | Exact number in common notation or as decimal integer with suffix | `gql-compat:optional/gl05/exact-number-with-suffix` | `GL05_Literals` |
| GL06 | Exact number in scientific notation with suffix | `gql-compat:optional/gl06/exact-number-scientific-with-suffix`; `gql-compat:optional/gl06/exponent-sign` | None: the spelling of a literal, which GL05 measures |
| GL07 | Approximate number in common notation or as decimal integer with suffix | `gql-compat:optional/gl07/approximate-number-with-suffix`; `gql-compat:optional/gl09/float-number-suffix` | None: the spelling of a literal, which GL05 measures |
| GL08 | Approximate number in scientific notation with suffix | `gql-compat:optional/gl08/approximate-number-scientific-with-suffix` | None: the spelling of a literal, which GL05 measures |
| GL09 | Optional float number suffix | `gql-compat:optional/gl09/float-number-suffix` | None: the spelling of a literal, which GL05 measures |
| GL10 | Optional double number suffix | `gql-compat:optional/gl10/double-number-suffix` | None: the spelling of a literal, which GL05 measures |
| GL11 | Opt-out character escaping | `gql-compat:optional/gl11/opt-out-character-escaping` | None: the spelling of a literal, which GL05 measures |
| GL12 | SQL datetime and interval formats | `gql-compat:optional/gl12/sql-interval-year-to-month`; `gql-compat:optional/gl12/sql-interval-day-to-second` | None: the spelling of a literal, which GL05 measures |
| GP01 | Inline procedure | `gql-compat:optional/gp01/inline-procedure`; `gql-compat:optional/gp01/call-a-body-that-writes` | None: GP02 and GP03 measure the calls, with each scope |
| GP02 | Inline procedure with implicit nested variable scope | `gql-compat:optional/gp02/implicit-variable-scope` | `GP02_CallImplicitScope` |
| GP03 | Inline procedure with explicit nested variable scope | `gql-compat:optional/gp03/explicit-variable-scope`; `gql-compat:optional/gp03/empty-variable-scope` | `GP03_CallExplicitScope` |
| GP04 | Named procedure calls | `opencypher:clauses/call/Call1.feature:Scenario: [1] Standalone call to procedure that takes no arguments and yields no results` | None: the time of a named procedure is its own: `algs/algorithms` measures the algorithms |
| GP05 | Procedure-local value variable definitions | `gql-compat:optional/gp05/value-variable-definition`; `gql-compat:optional/gp05/typed-value-variable-definition` | `GP05_LocalValue` |
| GP06 | Procedure-local value variable definitions: value variables based on simple expressions | `gql-compat:optional/gp05/value-variable-definition`; `gql-compat:optional/gp05/typed-value-variable-definition` | None: GP05 and GP07 measure the definitions |
| GP07 | Procedure-local value variable definitions: value variable based on subqueries | `gql-compat:optional/gp07/value-variable-from-a-subquery` | `GP07_LocalValueSubquery` |
| GP08 | Procedure-local binding table variable definitions | `gql-compat:optional/gp08/binding-table-variable-from-a-subquery`; `gql-compat:optional/gp09/binding-table-variable-from-a-reference` | None: the table of GE02, given by the caller |
| GP09 | Procedure-local binding table variable definitions: binding table variables based on simple expressions or references | `gql-compat:optional/gp09/binding-table-variable-from-a-reference` | None: the table of GE02, given by the caller |
| GP10 | Procedure-local binding table variable definitions: binding table variables based on subqueries | `gql-compat:optional/gp08/binding-table-variable-from-a-subquery` | `GP10_LocalBindingTable` |
| GP11 | Procedure-local graph variable definitions | `gql-compat:optional/gp11/graph-variable-definition`; `gql-compat:optional/gp11/graph-variable-named-as-a-variable` | None: resolved once for a statement: GQ01 and GP12 measure the use of a graph |
| GP12 | Procedure-local graph variable definitions: graph variables based on simple expressions or references | `gql-compat:optional/gp11/graph-variable-definition`; `gql-compat:optional/gp11/graph-variable-named-as-a-variable` | `GP12_LocalGraph` |
| GP13 | Procedure-local graph variable definitions: graph variables based on subqueries | `test:api::tests::values::definitions::definitions` | None: resolved once for a statement: GQ01 and GP12 measure the use of a graph |
| GP14 | Binding tables as procedure arguments | `test:api::tests::values::procedures::arguments` | None: the table of GE02, given by the caller |
| GP15 | Graphs as procedure arguments | `test:api::tests::values::procedures::arguments` | None: resolved once for a statement: GQ01 and GP12 measure the use of a graph |
| GP16 | AT schema clause | `gql-compat:optional/gp16/at-schema-clause` | None: resolved once for a statement, when it is bound |
| GP17 | Binding variable definition block | `gql-compat:optional/gp05/value-variable-definition`; `gql-compat:optional/gp05/typed-value-variable-definition` | None: GP05 and GP07 measure the definitions |
| GP18 | Catalog and data statement mixing | `gql-compat:optional/gp01/call-a-body-that-changes-the-catalog`; `gql-compat:optional/gp18/catalog-and-data-statement-mixing` | `GP18_DropMixed`; `GP18_MixedStatement` |
| GQ01 | USE graph clause | `gql-compat:optional/gq01/use-current-graph`; `gql-compat:optional/gq01/use-home-graph` | `GQ01_InsertInGraph`; `GQ01_UseGraph` |
| GQ02 | Composite query: OTHERWISE | `gql-compat:optional/gq02/otherwise` | `GQ02_Otherwise` |
| GQ03 | Composite query: UNION | `gql-compat:optional/gq03/union-distinct`; `gql-compat:optional/gq03/union-all`; `opencypher:clauses/union/Union1.feature:Scenario: [1] Two elements, both unique, distinct` | `GQ03_UnionAll`; `GQ03_UnionChain`; `GQ03_UnionDistinct` |
| GQ04 | Composite query: EXCEPT DISTINCT | `gql-compat:optional/gq04/except-distinct` | `GQ04_ExceptDistinct` |
| GQ05 | Composite query: EXCEPT ALL | `gql-compat:optional/gq05/except-all` | `GQ05_ExceptAll` |
| GQ06 | Composite query: INTERSECT DISTINCT | `gql-compat:optional/gq06/intersect-distinct` | `GQ06_IntersectDistinct` |
| GQ07 | Composite query: INTERSECT ALL | `gql-compat:optional/gq07/intersect-all` | `GQ07_IntersectAll` |
| GQ08 | FILTER statement | `gql-compat:optional/gq08/filter-search-condition`; `gql-compat:optional/gq08/filter-where-clause`; `opengql-tck:expressions/boolean/Boolean1.feature:Scenario: [5] Conjunction is commutative on null` | `GQ08_Filter`; `GQ08_LongDisjunction` |
| GQ09 | LET statement | `gql-compat:optional/gq09/let-statement`; `gql-compat:optional/gq15/group-by-a-bound-variable` | `GQ09_Let`; `GQ09_LetChain` |
| GQ10 | FOR statement: list value support | `gql-compat:optional/gq10/for-over-list`; `gql-compat:optional/gq11/for-with-ordinality` | `GQ10_ForList` |
| GQ11 | FOR statement: WITH ORDINALITY | `gql-compat:optional/gq11/for-with-ordinality` | `GQ11_ForOrdinality` |
| GQ12 | ORDER BY and page statement: OFFSET clause | `gql-compat:optional/gq12/offset`; `gql-compat:optional/gq13/offset-and-limit`; `opencypher:clauses/return-skip-limit/ReturnSkipLimit1.feature:Scenario: [4] Accept skip zero` | `GQ12_Offset` |
| GQ13 | ORDER BY and page statement: LIMIT clause | `gql-compat:optional/gq13/limit`; `gql-compat:optional/gq13/offset-and-limit`; `opencypher:clauses/return-skip-limit/ReturnSkipLimit2.feature:Scenario: [5] ORDER BY with LIMIT 0 should not generate errors` | `GQ13_TopK` |
| GQ14 | Complex expressions in sort keys | `gql-compat:optional/gq14/complex-sort-key` | `GQ14_ComplexSortKey` |
| GQ15 | GROUP BY clause | `gql-compat:optional/gq15/empty-grouping-set`; `gql-compat:optional/gq15/group-by-a-bound-variable` | `GQ15_DistinctAggregates`; `GQ15_GroupByEdge`; `GQ15_GroupByNode`; `GQ15_GroupByNothing` |
| GQ16 | Pre-projection aliases in sort keys | `gql-compat:optional/gq16/pre-projection-sort-key` | `GQ16_PreProjectionSortKey` |
| GQ17 | Element-wise group variable operations | `gql-compat:optional/gq17/group-variable-element-wise` | `GQ17_GroupVariable` |
| GQ18 | Scalar subqueries | `gql-compat:optional/gq18/scalar-subquery`; `gql-compat:optional/gq18/correlated-scalar-subquery` | `GQ18_ScalarSubquery` |
| GQ19 | Graph pattern YIELD clause | `gql-compat:optional/gq19/graph-pattern-yield`; `gql-compat:optional/gq19/graph-pattern-yield-two-items` | `GQ19_Yield` |
| GQ20 | Advanced linear composition with NEXT | `gql-compat:optional/gq20/next-composition`; `gql-compat:optional/gq20/next-yield`; `opengql-tck:statements/catalog-modifying/create/schemas/Create1.feature:Scenario: [9] Create schema statement fails, if combined with other statements` | `GQ20_Next`; `GQ20_NextChain`; `GQ20_NextJoin` |
| GQ21 | OPTIONAL: Multiple MATCH statements | `gql-compat:optional/gq21/optional-match-block` | `GQ21_OptionalBlock`; `GQ21_OptionalMatch` |
| GQ22 | EXISTS predicate: multiple MATCH statements | `gql-compat:optional/gq22/exists-multiple-match` | `GQ22_Exists`; `GQ22_ExistsTwoMatches` |
| GQ23 | FOR statement: binding table support | `gql-compat:optional/gp08/binding-table-variable-from-a-subquery`; `gql-compat:optional/gp09/binding-table-variable-from-a-reference` | `GQ23_ForBindingTable` |
| GQ24 | FOR statement: WITH OFFSET | `gql-compat:optional/gq24/for-with-offset` | `GQ24_ForOffset` |
| GS01 | SESSION SET command: session-local graph parameters | `gql-compat:optional/gs01/session-set-graph-parameter` | None: a command that changes one value of the session: GS04, GS07 and GS15 measure the path of a command |
| GS02 | SESSION SET command: session-local binding table parameters | `test:api::tests::session_state::a_session_parameter_of_each_kind` | None: a command that changes one value of the session: GS04, GS07 and GS15 measure the path of a command |
| GS03 | SESSION SET command: session-local value parameters | `gql-compat:optional/gs03/session-set-value-parameter`; `gql-compat:optional/gs14/session-set-value-from-expression` | None: a command that changes one value of the session: GS04, GS07 and GS15 measure the path of a command |
| GS04 | SESSION RESET command: reset all characteristics | `gql-compat:optional/gs04/session-reset-all-characteristics` | `GS04_ResetAll` |
| GS05 | SESSION RESET command: reset session schema | `gql-compat:optional/gs05/session-reset-schema` | None: a command that changes one value of the session: GS04, GS07 and GS15 measure the path of a command |
| GS06 | SESSION RESET command: reset session graph | `gql-compat:optional/gs06/session-reset-graph` | None: a command that changes one value of the session: GS04, GS07 and GS15 measure the path of a command |
| GS07 | SESSION RESET command: reset time zone displacement | `gql-compat:optional/gs07/session-reset-time-zone` | `GS07_ResetTimeZone` |
| GS08 | SESSION RESET command: reset all session parameters | `gql-compat:optional/gs08/session-reset-parameters` | None: a command that changes one value of the session: GS04, GS07 and GS15 measure the path of a command |
| GS10 | SESSION SET command: session-local binding table parameters based on subqueries | `test:api::tests::session_state::a_session_parameter_of_each_kind` | None: a command that changes one value of the session: GS04, GS07 and GS15 measure the path of a command |
| GS11 | SESSION SET command: session-local value parameters based on subqueries | `test:api::tests::session_state::a_session_parameter_of_each_kind` | None: a command that changes one value of the session: GS04, GS07 and GS15 measure the path of a command |
| GS12 | SESSION SET command: session-local graph parameters based on simple expressions or references | `gql-compat:optional/gs01/session-set-graph-parameter` | None: a command that changes one value of the session: GS04, GS07 and GS15 measure the path of a command |
| GS13 | SESSION SET command: session-local binding table parameters based on simple expressions or references | `test:api::tests::session_state::a_session_parameter_of_each_kind` | None: a command that changes one value of the session: GS04, GS07 and GS15 measure the path of a command |
| GS14 | SESSION SET command: session-local value parameters based on simple expressions | `gql-compat:optional/gs14/session-set-value-from-expression` | None: a command that changes one value of the session: GS04, GS07 and GS15 measure the path of a command |
| GS15 | SESSION SET command: set time zone displacement | `gql-compat:optional/gs15/session-set-time-zone`; `gql-compat:optional/gs07/session-reset-time-zone` | `GS15_ReadTimeZone`; `GS15_SetTimeZone` |
| GS16 | SESSION RESET command: reset individual session parameters | `gql-compat:optional/gs16/session-reset-one-parameter` | None: a command that changes one value of the session: GS04, GS07 and GS15 measure the path of a command |
| GT01 | Explicit transaction commands | `gql-compat:optional/gt01/start-transaction-and-commit`; `gql-compat:condition/25g01/transaction-inside-a-transaction`; `opengql-tck:statements/catalog-modifying/create/schemas/Create1.feature:Scenario: [8] Create schema statement fails from read-only transaction` | `GT01_AfterRollback`; `GT01_Rollback`; `GT01_StartTransaction` |
| GT02 | Specified transaction characteristics | `gql-compat:optional/gt02/read-only-transaction`; `gql-compat:condition/25g03/write-in-a-read-only-transaction`; `opengql-tck:statements/catalog-modifying/create/schemas/Create1.feature:Scenario: [8] Create schema statement fails from read-only transaction` | None: GT01 measures the same command without a characteristic |
| GT03 | Use of multiple graphs in a transaction | `gql-compat:optional/gt03/two-graphs-written-in-one-transaction` | None: GP18 and GQ01 measure statements that use other graphs |
| GV01 | 8 bit unsigned integer numbers | `gql-compat:optional/gv01/uint8`; `gql-compat:optional/gg23/property-typed-as-a-sized-integer` | None: a number has no declared width: its work is that of GV02, GV12, GV14 or GV16 |
| GV02 | 8 bit signed integer numbers | `gql-compat:optional/gv02/int8`; `gql-compat:condition/22003/number-out-of-range-for-its-type` | `GV02_Int8` |
| GV03 | 16 bit unsigned integer numbers | `gql-compat:optional/gv03/uint16`; `gql-compat:optional/gg23/property-typed-as-a-sized-integer` | None: a number has no declared width: its work is that of GV02, GV12, GV14 or GV16 |
| GV04 | 16 bit signed integer numbers | `gql-compat:optional/gv04/int16`; `gql-compat:optional/gg23/property-typed-as-a-verbose-integer` | None: a number has no declared width: its work is that of GV02, GV12, GV14 or GV16 |
| GV05 | Small unsigned integer numbers | `gql-compat:optional/gv05/usmallint`; `gql-compat:optional/gg23/property-typed-as-a-sized-integer` | None: a number has no declared width: its work is that of GV02, GV12, GV14 or GV16 |
| GV06 | 32 bit unsigned integer numbers | `gql-compat:optional/gv06/uint32`; `gql-compat:optional/gg23/property-typed-as-a-sized-integer` | None: a number has no declared width: its work is that of GV02, GV12, GV14 or GV16 |
| GV07 | 32 bit signed integer numbers | `gql-compat:optional/gv07/int32`; `gql-compat:optional/gg23/property-typed-as-a-verbose-integer` | None: a number has no declared width: its work is that of GV02, GV12, GV14 or GV16 |
| GV08 | Regular unsigned integer numbers | `gql-compat:optional/gv08/uint` | None: a number has no declared width: its work is that of GV02, GV12, GV14 or GV16 |
| GV09 | Specified integer number precision | `gql-compat:optional/gv09/specified-integer-precision` | None: a number has no declared width: its work is that of GV02, GV12, GV14 or GV16 |
| GV10 | Big unsigned integer numbers | `gql-compat:optional/gv10/ubigint`; `gql-compat:optional/gg23/property-typed-as-a-sized-integer` | None: a number has no declared width: its work is that of GV02, GV12, GV14 or GV16 |
| GV11 | 64 bit unsigned integer numbers | `gql-compat:optional/gv11/uint64`; `gql-compat:optional/gg23/property-typed-as-a-sized-integer` | None: a number has no declared width: its work is that of GV02, GV12, GV14 or GV16 |
| GV12 | 64 bit signed integer numbers | `gql-compat:optional/gv12/int64`; `gql-compat:optional/gg23/property-typed-as-a-verbose-integer` | `GV12_Int64` |
| GV13 | 128 bit unsigned integer numbers | `gql-compat:optional/gv13/uint128` | None: a number has no declared width: its work is that of GV02, GV12, GV14 or GV16 |
| GV14 | 128 bit signed integer numbers | `gql-compat:optional/gv14/int128` | `GV14_Int128` |
| GV15 | 256 bit unsigned integer numbers | `gql-compat:optional/gv15/uint256` | None: a number has no declared width: its work is that of GV02, GV12, GV14 or GV16 |
| GV16 | 256 bit signed integer numbers | `gql-compat:optional/gv16/int256` | `GV16_Int256`; `GV16_StoredInt256` |
| GV17 | Decimal numbers | `gql-compat:optional/gv17/decimal` | `GV17_Decimal`; `GV17_StoredDecimal` |
| GV18 | Small signed integer numbers | `gql-compat:optional/gv18/smallint`; `gql-compat:optional/gg23/property-typed-as-a-verbose-integer` | None: a number has no declared width: its work is that of GV02, GV12, GV14 or GV16 |
| GV19 | Big signed integer numbers | `gql-compat:optional/gv19/bigint`; `gql-compat:optional/gg23/property-typed-as-a-verbose-integer` | None: a number has no declared width: its work is that of GV02, GV12, GV14 or GV16 |
| GV20 | 16 bit floating point numbers | `gql-compat:optional/gv20/float16` | None: a float has no declared width: its work is that of GV21, GV25 or GV26 |
| GV21 | 32 bit floating point numbers | `gql-compat:optional/gv21/float32` | `GV21_Float32` |
| GV22 | Specified floating point number precision | `gql-compat:optional/gv22/specified-float-precision` | None: a float has no declared width: its work is that of GV21, GV25 or GV26 |
| GV23 | Floating point type name synonyms | `gql-compat:optional/gv23/float-synonyms` | None: a float has no declared width: its work is that of GV21, GV25 or GV26 |
| GV24 | 64 bit floating point numbers | `gql-compat:optional/gv24/float64`; `gql-compat:optional/ga01/binary-floating-point-arithmetic` | None: a float has no declared width: its work is that of GV21, GV25 or GV26 |
| GV25 | 128 bit floating point numbers | `gql-compat:optional/gv25/float128` | `GV25_Float128` |
| GV26 | 256 bit floating point numbers | `gql-compat:optional/gv26/float256` | `GV26_Float256` |
| GV30 | Specified character string minimum length | `gql-compat:optional/gv30/string-minimum-length`; `gql-compat:optional/gg23/property-typed-as-a-bounded-string` | None: one comparison of a length, which has no work to measure alone |
| GV31 | Specified character string maximum length | `gql-compat:optional/gv31/string-maximum-length`; `gql-compat:condition/22001/string-truncated-by-a-cast` | None: one comparison of a length, which has no work to measure alone |
| GV32 | Specified character string fixed length | `gql-compat:optional/gv32/string-fixed-length`; `gql-compat:optional/gg23/property-typed-as-a-bounded-string` | None: one comparison of a length, which has no work to measure alone |
| GV35 | Byte string types | `gql-compat:optional/gv35/byte-length`; `gql-compat:optional/gv35/byte-string-concatenation` | `GV35_StoredBytes` |
| GV36 | Specified byte string minimum length | `gql-compat:optional/gv36/byte-string-minimum-length` | None: one comparison of a length, which has no work to measure alone |
| GV37 | Specified byte string maximum length | `gql-compat:optional/gv37/byte-string-maximum-length`; `gql-compat:optional/gv36/byte-string-minimum-length` | None: one comparison of a length, which has no work to measure alone |
| GV38 | Specified byte string fixed length | `gql-compat:optional/gv38/byte-string-fixed-length` | None: one comparison of a length, which has no work to measure alone |
| GV39 | Temporal types: date, local datetime and local time support | `gql-compat:condition/22007/invalid-date-format`; `gql-compat:optional/ga05/cast-string-to-date`; `opengql-tck:statements/catalog-modifying/drop/drop1.feature:Scenario: [5] Raise error condition dropping a schema whose name identifies a graph type`; `opencypher:expressions/temporal/Temporal2.feature:Scenario Outline: [1] Should parse date from string` | `GV39_DateComparison` |
| GV40 | Temporal types: zoned datetime and zoned time support | `gql-compat:optional/gv40/zoned-temporal-types`; `gql-compat:optional/gg23/property-typed-as-a-zoned-instant` | `GV40_ZonedDatetime` |
| GV41 | Temporal types: duration support | `gql-compat:optional/gv41/duration-added-to-a-duration`; `gql-compat:optional/gv41/duration-subtracted-from-a-duration`; `opencypher:expressions/temporal/Temporal1.feature:Scenario Outline: [12] Should construct duration` | `GV41_Durations` |
| GV45 | Record types | `gql-compat:optional/gv45/record-value`; `gql-compat:optional/gv45/record-field-read`; `opengql-tck:expressions/boolean/Boolean1.feature:Scenario Outline: [8] Fail on conjunction of at least one non-booleans`; `opencypher:expressions/literals/Literals8.feature:Scenario: [1] Return an empty map` | `GV45_Records` |
| GV46 | Closed record types | `gql-compat:optional/gv46/closed-record-type`; `gql-compat:optional/gv48/nested-record-type` | None: GV45 measures records, and GA06 the test of a type |
| GV47 | Open record types | `gql-compat:optional/gv45/record-type` | None: GV45 measures records, and GA06 the test of a type |
| GV48 | Nested record types | `gql-compat:optional/gv48/nested-record-type` | None: GV45 measures records, and GA06 the test of a type |
| GV50 | List value types | `gql-compat:mandatory/value/list-concatenation`; `gql-compat:optional/gv50/list-value-constructor`; `opengql-tck:expressions/boolean/Boolean1.feature:Scenario Outline: [8] Fail on conjunction of at least one non-booleans`; `opencypher:expressions/literals/Literals7.feature:Scenario: [1] Return an empty list` | `GV50_ListTrim`; `GV50_ListTyped` |
| GV55 | Path value types | `gql-compat:optional/gv55/path-value-type` | `GV55_PathTyped` |
| GV60 | Graph reference value types | `gql-compat:optional/gv60/graph-reference-type`; `gql-compat:optional/ge01/graph-value-written-with-graph` | None: resolved once for a statement: GQ01 and GP12 measure the use of a graph |
| GV61 | Binding table reference value types | `test:query::exec::feature_tests::binding_tables` | None: the table of GE02, given by the caller |
| GV65 | Dynamic union types | `gql-compat:optional/gv66/open-dynamic-union` | None: GV67 and GA06 measure the test of a type with members |
| GV66 | Open dynamic union types | `gql-compat:optional/gv66/open-dynamic-union` | None: GV67 and GA06 measure the test of a type with members |
| GV67 | Closed dynamic union types | `gql-compat:optional/gv67/closed-dynamic-union` | `GV67_ClosedUnion` |
| GV68 | Dynamic property value types | `gql-compat:optional/gv68/dynamic-property-value-type` | None: GV67 and GA06 measure the test of a type with members |
| GV70 | Immaterial value types | `gql-compat:optional/gv71/null-type` | None: GV67 and GA06 measure the test of a type with members |
| GV71 | Immaterial value types: null type support | `gql-compat:optional/gv71/null-type` | None: GV67 and GA06 measure the test of a type with members |
| GV72 | Immaterial value types: empty type support | `gql-compat:optional/gv72/empty-type` | None: GV67 and GA06 measure the test of a type with members |
| GV90 | Explicit value type nullability | `gql-compat:optional/gv90/explicit-nullability`; `gql-compat:condition/22004/null-into-a-not-null-type`; `opengql-tck:statements/catalog-modifying/create/graph-types/Create1.feature:Scenario: [3] Create a single node type with one label, and two properties` | `GV90_NotNull` |
<!-- /features -->

## Syntax beyond the grammar

`lpg` reads the language of `GQL.g4`, and in addition:

- **Three forms of the ISO BNF insert that `GQL.g4` lacks**: `TEMP` before the variable of an element pattern, `NO BINDINGS` after `RETURN` or `YIELD`, and `GROUP LIST` and `GROUP ARRAY`. The rules for their meaning are not available, so that meaning is unverified.
- **One form that is not of the standard**: the type `DURATION` without a qualifier, in a graph type, for a property that takes every duration ([BR-GQL-001](functional-spec/functional-requirements.md#gql)).
- **One form for a feature that `GQL.g4` has no rule for**: the external object reference of GH01 is a URI in single quotes after `COPY OF`.

It refuses these texts, which `GQL.g4` accepts:

- a decimal integer literal of more than one digit that starts with `0`, such as `012`, with 42001;
- a delimited name that is empty or holds U+0000, with 42000;
- an expression, a pattern or a type of more than 256 levels, where each operator of a chain such as `a + b + c` is a level, with 42001. A construct whose levels take much stack may reach its limit earlier.

A text of the grammar that breaks a rule of types or of names, such as an undefined variable, is refused too; the grammar does not state these rules.

Extensions add no syntax. Points, the distance between them, the listings of the catalog, the graph algorithms and the procedures of the application are procedures and functions that `CALL` invokes. Points are values of a type that the standard does not have ([FR-TYPE-002](functional-spec/functional-requirements.md#types)).

## Implementation-defined items

ISO/IEC 39075 leaves 117 items to the implementation, which must document its choice. The codes are those of the ISO insert; the subjects are in this project's words. The last column names a test in `src/` that shows the behaviour or, where a test cannot, the file and the text in it that decides. [BR-GQL-002](functional-spec/functional-requirements.md#gql) records who decided each item, and the technical specification its source.

| Item | Subject | What lpg does | Where it shows |
|---|---|---|---|
| IA001 | Declared type of a result | Not exposed: a result has the names of its columns and its values. | `api::tests::values::items::sessions_and_outcomes` |
| IA002 | Chaining of status objects | An error has a cause, which may have a cause, to any depth. The warnings that a statement raised come with its error or its summary, one object for each condition. | `api::tests::values::items::sessions_and_outcomes`; `api::tests::statuses::a_failure_and_its_record` |
| IA003 | Operations on unnormalised strings | They read the code points as written; nothing is normalised implicitly. | `api::tests::values::items::texts_names_and_strings` |
| IA004 | Value of an approximate literal | IEEE 754: the nearest value of the format, ties to even. | `api::tests::values::items::numbers_and_times` |
| IA005 | Rounding or truncation on assignment | Rounding: decimals half away from zero, floats to nearest with ties to even. | `api::tests::values::items::numbers_and_times` |
| IA006 | Choice between two approximations | The nearest; of two that are equally near, the one with an even significand. | `api::tests::values::items::numbers_and_times` |
| IA007 | Other numbers with approximations | None: only the floating-point types are approximate. | `query::exec::number_tests::arithmetic_of_exact_and_approximate_numbers` |
| IA010 | Boundaries of arithmetic | `+`, `−` and `*` of two INT64 values stay in INT64; with a wider integer they are exact up to 256 bits; decimals have at most 38 digits. A result outside fails with 22003. | `api::tests::values::items::numbers_and_times`; `query::exec::number_tests::arithmetic_of_exact_and_approximate_numbers` |
| IA011 | Rounding or truncation in a division | Integers truncate toward zero. Decimals round half away from zero, floats to nearest. | `api::tests::values::items::numbers_and_times` |
| IA012 | A GQL Flagger that flags implementation-defined features | lpg has no GQL Flagger. | No code: no interface of the crate flags language |
| IA013 | An exception in a selective path pattern | It fails the statement, unless no path through the failing element can belong to the answer or no further row is asked for. | `query::exec::row_error_tests::a_shortest_search_fails_only_for_a_path_it_needs` |
| IA014 | NULL without a type from its context | No exception. | `api::tests::values::items::types_and_constructed_values` |
| IA015 | Padding of strings in a comparison | None: `'a'` and `'a '` differ. | `api::tests::values::items::texts_names_and_strings` |
| IA016 | Byte strings that differ only in trailing X'00' | They differ. | `api::tests::values::items::texts_names_and_strings` |
| IA017 | Several assignments to one property | An exception, 22G0M, when one row assigns a property of one element twice. When two rows assign it, the value of the last row stays. | `api::tests::values::items::patterns_writes_and_evaluation`; `query::exec::statement_tests::the_rows_of_a_set_do_not_see_each_other` |
| IA019 | Bidirectional control characters in string literals | Permitted. | `api::tests::values::items::texts_names_and_strings` |
| IA020 | Private-use characters in identifiers | Permitted in delimited identifiers only. | `api::tests::values::items::texts_names_and_strings`; `query::lexer::tests::identifier_sets_have_the_measured_sizes` |
| IA021 | Loss of least significant digits on assignment | No exception: the value is rounded, as IA005 states. A decimal or a float outside the range of its type fails with 22003, an integer with 22G03. | `api::tests::values::items::numbers_and_times` |
| IA023 | Newline character | U+000A and U+000D each end a simple comment. Only U+000A starts a new line in the position of an error. | `api::tests::values::items::texts_names_and_strings` |
| IA025 | Effect of the IEEE 754 values | Infinity and NaN are results of arithmetic. With NaN, `<>` is true and every other comparison false; in the sort order NaN is the greatest number. | `api::tests::values::items::numbers_and_times`; `query::exec::number_tests::arithmetic_of_exact_and_approximate_numbers` |
| IA026 | Leap seconds and discontinuities in calendars | None: a minute has 60 seconds, and second 60 is refused with 22007. | `api::tests::values::items::numbers_and_times` |
| ID001 | Principal | The string that the application gives for the session or, over Bolt, that its `Authoriser` returns. | `api::tests::values::items::sessions_and_outcomes`; `api::tests::api::sessions_trust_their_principal_and_refuse_a_concurrent_request` |
| ID002 | Home schema and home graph of a principal | Those given for the session, else `/public` and `/public/lpg`. | `api::tests::values::items::sessions_and_outcomes`; `api::tests::api::sessions_trust_their_principal_and_refuse_a_concurrent_request` |
| ID003 | Privileges | The answers of the application's `Authoriser`, asked before each action. | `api::tests::auth::each_pair_is_asked_once_per_statement` |
| ID004 | Element type of a constructed value without elements | `ANY`. An empty list belongs to every list type; a record gives each field a value. | `api::tests::values::items::types_and_constructed_values` |
| ID005 | Declared type of `ELEMENTS` | Not exposed (IA001): a list of the references to the nodes and edges of the path, in order. | `api::tests::values::items::patterns_writes_and_evaluation` |
| ID006 | Default transaction characteristics | Read and write, serializable. | `api::tests::access::the_list_of_access_modes`; `api::tests::api::write_skew_commits_under_snapshot_isolation_only` |
| ID016 | Translations of condition texts | None: the texts are in English. | `gqlstatus::tests::a_status_shows_its_code_class_and_description` |
| ID017 | Diagnostic information | `OPERATION`, `OPERATION_CODE`, `CURRENT_SCHEMA`, and the position in the text if there is one. | `api::tests::statuses::a_failure_and_its_record` |
| ID022 | Default collation | The order of the Unicode code points. | `api::tests::values::items::texts_names_and_strings` |
| ID023 | Preferred names of string types | `STRING` and `BYTES`; `CHAR(n)` and `BINARY(n)` for a fixed length. | `query::binder::type_tests::a_type_reads_back_from_its_text_and_bytes` |
| ID028 | Binary precision of the integer types | 8, 16, 32, 64, 128 and 256 bits, signed and unsigned. `INT` and `BIGINT` have 64, `SMALLINT` 16. | `query::exec::number_tests::integer_types_end_where_their_bits_do` |
| ID034 | Decimal precision of the decimal types | That declared, at most 38 digits; `DECIMAL` alone is `DECIMAL(38, 0)`. | `api::tests::values::items::numbers_and_times`; `query::exec::number_tests::casts_to_narrower_types` |
| ID037 | Binary precision and scale of the approximate types | The IEEE 754 binary formats of 16, 32, 64, 128 and 256 bits. | `query::exec::number_tests::casts_to_narrower_types` |
| ID048 | Default time zone displacement | UTC. | `api::tests::values::items::sessions_and_outcomes`; `api::tests::session_state::the_time_zone_of_a_session` |
| ID049 | Default session parameters | None. | `api::tests::values::items::sessions_and_outcomes` |
| ID057 | Type of list element ordinal positions | INT64, from 1. | `api::tests::values::items::types_and_constructed_values` |
| ID058 | Type of list element position offsets | INT64, from 0. | `api::tests::values::items::types_and_constructed_values` |
| ID059 | Type of `COUNT` | INT64. | `api::tests::values::items::numbers_and_times` |
| ID061 | Type of `SESSION_USER` | `STRING`: the principal. | `api::tests::values::items::sessions_and_outcomes` |
| ID062 | Type of a non-negative integer specification | INT64, from 0. A negative parameter fails with 22G02, another value that is no INT64 with 22G03. | `api::tests::values::items::numbers_and_times`; `query::exec::limit_tests::a_page_value_that_is_not_a_non_negative_integer_fails` |
| ID063 | Type of arithmetic with an approximate operand | The wider of the two floating-point formats, at least FLOAT64. | `api::tests::values::items::numbers_and_times`; `query::exec::number_tests::arithmetic_of_exact_and_approximate_numbers` |
| ID064 | Type of arithmetic of exact operands | A decimal when either operand is one, else an integer. | `api::tests::values::items::numbers_and_times` |
| ID065 | Precision of exact sums and differences | INT64 for two INT64 values, 256 bits with a wider one; for decimals the larger scale and at most 38 digits. | `api::tests::values::items::numbers_and_times` |
| ID066 | Precision of exact products | As ID065, but the scale is the sum of the scales. | `api::tests::values::items::numbers_and_times` |
| ID067 | Precision and scale of exact quotients | Integers: scale 0. Decimals: the larger scale plus 6 digits, at most 38. | `api::tests::values::items::numbers_and_times` |
| ID068 | Type of length expressions | INT64. | `api::tests::values::items::texts_names_and_strings` |
| ID069 | Type of the numeric functions | FLOAT64; `SQRT` of a FLOAT128 or FLOAT256 keeps its format. `ABS`, `MOD`, `CEIL` and `FLOOR` keep an exact argument exact. | `api::tests::values::items::numbers_and_times`; `query::exec::number_tests::numeric_functions` |
| ID070 | Type of a cardinality expression | INT64. | `api::tests::values::items::types_and_constructed_values` |
| ID074 | Precision of an exact numeric result | As ID065 to ID067. | `query::exec::number_tests::arithmetic_of_exact_and_approximate_numbers` |
| ID075 | Precision of an approximate numeric result | That of the format of ID063: 53 bits for FLOAT64. | `query::exec::number_tests::constants_and_parameters_give_the_same_floats` |
| ID076 | Type of `ELEMENT_ID` | `STRING`. | `api::tests::values::items::patterns_writes_and_evaluation` |
| ID079 | Type of an approximate literal | FLOAT64. A literal with a point and no exponent, such as `1.5`, is exact: a decimal. | `api::tests::values::items::numbers_and_times` |
| ID085 | Type of NULL without a type from its context | `NULL`. | `api::tests::values::items::types_and_constructed_values` |
| ID086 | Default match mode | `DIFFERENT EDGES`. | `api::tests::values::items::patterns_writes_and_evaluation` |
| ID089 | `GRAPH` or `PROPERTY GRAPH` | `GRAPH`. | `src/types/value_type.rs` `"ANY GRAPH"` |
| ID090 | `NODE` or `VERTEX` | `NODE`. | `src/types/value_type.rs` `"NODE TYPE {} "` |
| ID091 | `EDGE` or `RELATIONSHIP` | `RELATIONSHIP` for a value, in messages and in the listings of the built-in procedures; `EDGE` in the text of a type, such as the column `definition` of `show_catalog()`. | `src/query/expr/mod.rs` `Value::Edge(_) => "RELATIONSHIP"`; `src/types/value_type.rs` `"EDGE TYPE {} "` |
| ID095 | Exact type of `SUM` | INT64 for INT64 values. With a decimal or a wider integer among them the total is exact. | `api::tests::values::items::numbers_and_times`; `query::exec::number_tests::arithmetic_of_exact_and_approximate_numbers` |
| ID096 | Exact type of `AVG` | A decimal with 6 more digits of scale when a value is a decimal. The average of integers is FLOAT64. | `api::tests::values::items::numbers_and_times` |
| ID097 | Approximate type of `SUM` and `AVG` | FLOAT64; FLOAT128 or FLOAT256 when a value has it. A sum of INT64 values outside INT64 is a FLOAT64. | `api::tests::values::items::numbers_and_times`; `query::expr::tests::accumulators_ignore_nulls_widen_sums_and_deduplicate` |
| ID098 | Type of `STDDEV_POP` and `STDDEV_SAMP` | FLOAT64. | `api::tests::values::items::numbers_and_times`; `query::expr::tests::accumulators_ignore_nulls_widen_sums_and_deduplicate` |
| ID099 | Type of the binary set functions | `PERCENTILE_CONT`: FLOAT64, interpolated. `PERCENTILE_DISC`: a value of its input. | `api::tests::values::items::numbers_and_times`; `query::exec::feature_tests::percentiles` |
| IE001 | What a URI or URL identifies | A graph type that the application supplies for the text after `COPY OF`, through its `GraphTypeResolver`. | `api::tests::external::the_application_gives_the_type` |
| IE002 | Isolation levels and access modes | Serializable, or snapshot isolation chosen for a transaction through the Rust API. There is no access mode besides `READ ONLY` and `READ WRITE`. | `api::tests::api::write_skew_commits_under_snapshot_isolation_only`; `api::tests::access::the_list_of_access_modes` |
| IE003 | UAX31-R1-1 profile | That of `GQL.g4`: `ID_Start` and `Pc` start an identifier, `ID_Continue` continues it. | `query::lexer::tests::identifier_sets_have_the_measured_sizes` |
| IE004 | Relaxations of serializable behaviour | Snapshot isolation, when the application asks for it. | `api::tests::api::write_skew_commits_under_snapshot_isolation_only` |
| IE005 | Language that does not conform to the syntax | 42001, with the position and what was expected. | `api::tests::values::items::texts_names_and_strings` |
| IE006 | Restrictions on mixed-mode transactions | None. | `api::tests::values::items::patterns_writes_and_evaluation` |
| IE007 | Conditions when such a restriction is violated | None, as there is no restriction. | `api::tests::values::items::patterns_writes_and_evaluation` |
| IE008 | Additional warnings | None: every warning is a condition of the standard. | `api::tests::statuses::warnings_and_their_order` |
| IE009 | Additional informational conditions | None. | `api::tests::statuses::warnings_and_their_order` |
| IE010 | Subclasses of successful completion | 00001, omitted result. | `api::tests::values::items::sessions_and_outcomes` |
| IL001 | Labels of an element | A node has from 0 to 2³² − 1, an edge exactly 1. The memory cap comes before the maximum. | `api::tests::values::items::patterns_writes_and_evaluation`; `src/types/record.rs` `u32::try_from(labels.len()).map_err(|_| TooLarge::Size)` |
| IL002 | Properties of an element | At most 2³² − 1. The memory cap comes before it. | `src/types/record.rs` `u32::try_from(entries.len()).map_err(|_| TooLarge::Size)` |
| IL003 | Key labels of an element type | A node type has from 1 to 63, or none when it is `()`; an edge type exactly 1. Others fail with 42012 to 42015. | `test_support::conformance::conditions::statements_raise_their_conditions`; `src/query/graph_type.rs` `MAX_KEY_LABELS: usize = 63` |
| IL009 | Length of a concatenation | That of its operands together. More than 2³² − 1 bytes fail with 22001. | `api::tests::values::items::texts_names_and_strings`; `src/query/expr/mod.rs` `x.len() + y.len() > u32::MAX as usize` |
| IL010 | Digits of an unsigned integer literal | No limit on the digits. An integer above the UINT256 maximum fails with 22003. | `api::tests::values::literals::radix_integers_raw_strings_and_comments`; `api::tests::values::items::texts_names_and_strings` |
| IL011 | Precision and scale of numbers | Integers: 256 bits, and `INT(p)` at most 76 digits, `UINT(p)` 77. Decimals: 38 digits, scale at most the precision. Floats: ID037. | `query::exec::number_tests::casts_to_narrower_types` |
| IL013 | Length of a string | At most 2³² − 1 characters or bytes can be declared, and a string has at most 2³² − 1 bytes; one that comes from a parameter or a procedure has at most 1 GiB. The memory cap comes before these. | `api::tests::values::literals::byte_strings_and_lengths`; `api::tests::limits::bounds::the_largest_value_is_accepted_and_spilled_only_within_the_cap` |
| IL015 | Cardinality of constructed values | A list or a record has at most 2³² − 1 parts, 1 GiB and 256 levels. | `api::tests::limits::bounds::a_deep_parameter_is_refused_in_every_use`; `api::tests::limits::bounds::the_largest_value_is_accepted_and_spilled_only_within_the_cap` |
| IL018 | Upper bound of a quantifier | 2⁶³ − 1. A larger one fails with 22003. | `query::exec::path_tests::quantifier_errors` |
| IL020 | Nesting of directories | No limit. | `catalog::tests::names_are_bounded_by_the_key_size_and_directories_nest_deeply` |
| IL023 | Exponent of an approximate type | That of its IEEE 754 format. A FLOAT64 literal above the maximum fails with 22003. | `query::exec::number_tests::arithmetic_of_exact_and_approximate_numbers` |
| IL024 | Fractional seconds | 9 digits. | `api::tests::values::items::numbers_and_times` |
| IS001 | Place of NULL in an order | After every other value when ascending, before when descending. `NULLS FIRST` and `NULLS LAST` override it. | `api::tests::values::items::types_and_constructed_values`; `query::exec::feature_tests::groups_and_sort_keys` |
| IV001 | Characters of a GQL text | Every Unicode scalar value, in UTF-8. | `api::tests::values::items::texts_names_and_strings` |
| IV002 | Comparison of essentially comparable values | By value; the technical specification has a table for each pair of types (TS-21). | `api::tests::values::items::types_and_constructed_values`; `api::tests::values::compare::every_pair_of_types` |
| IV003 | Normal form of GQL objects | A graph type: its text, with element types, labels and property types sorted by name. `show_catalog()` returns it. | `api::tests::graph_types::the_listed_definition_recreates_each_graph_type` |
| IV008 | Normal form of value types | The text of the type, with the short names of GQL (`INT`, `BOOL`). A union has its distinct members, without those that another encompasses, in the order of IW021. | `query::binder::type_tests::a_type_reads_back_from_its_text_and_bytes`; `api::tests::values::criteria::a_union_has_one_text`; `api::tests::values::unions::a_union_has_one_form` |
| IV010 | Comparison of universally comparable values | Values of different type groups: `=` is false, and `<`, `<=`, `>` and `>=` are NULL. | `api::tests::values::items::types_and_constructed_values`; `api::tests::values::compare::every_pair_of_types` |
| IV011 | Dynamic property value type | The union of booleans, numbers, strings, byte strings, the temporal types, points, and lists of one of these types without NULL. | `api::tests::values::items::types_and_constructed_values` |
| IV012 | Components of the open dynamic union type | Every value type. | `api::tests::values::items::types_and_constructed_values` |
| IV014 | Types that include a supertype of every static type | `ANY`. | `api::tests::values::items::types_and_constructed_values` |
| IV015 | Representation of an authorization identifier | None: no rule of `GQL.g4` or of the BNF insert uses one. A principal is a string of the Rust API (ID001). | No code: the syntax has no authorization identifier |
| IV016 | Additional text about a condition | An English message that says what failed and holds no value of the data. | `api::tests::values::items::sessions_and_outcomes`; `api::tests::obs::no_event_or_error_holds_a_parameter_value` |
| IV023 | Truncating whitespace | U+0020. For byte strings, X'00'. | `api::tests::values::literals::trim_functions`; `api::tests::values::literals::byte_strings_and_lengths` |
| IW001 | Creating and ending sessions, and submitting requests | `Database::session` creates a session, `SESSION CLOSE` or dropping it ends it, and `Session::execute` submits a request. Over Bolt, the messages of the protocol do. | `api::tests::values::items::sessions_and_outcomes`; `api::tests::api::sessions_trust_their_principal_and_refuse_a_concurrent_request` |
| IW002 | Authorization identifiers and their principals | The application manages them; over Bolt its `Authoriser` turns credentials into a principal. | `src/auth/mod.rs` `fn authenticate` |
| IW003 | The last request of a session | The one before `SESSION CLOSE`, or before the session is dropped. A later one fails with 08000. | `api::tests::values::items::sessions_and_outcomes` |
| IW004 | Another way to start and end transactions | `Session::begin`, `Transaction::commit` and `Transaction::rollback`. | `api::tests::api::text_and_api_act_on_one_transaction` |
| IW005 | How the outcome of a termination is told | Each call returns a `Result`. | `api::tests::api::text_and_api_act_on_one_transaction` |
| IW006 | Parameters of a request | A map from name to value, given with the request. It comes before the parameters of the session. | `api::tests::values::items::sessions_and_outcomes` |
| IW007 | How status objects are presented | An exception as an `Error`, a completion in the `Summary` of the result, each with its status objects. | `api::tests::values::items::sessions_and_outcomes`; `api::tests::statuses::warnings_and_their_order` |
| IW010 | External procedures | The application registers them on the open database through the Rust API. | `api::tests::procs::registered_procedures_and_functions_are_called_with_call` |
| IW011 | Type of an element variable of a pattern | The open node or edge reference type. | `api::tests::values::items::patterns_writes_and_evaluation` |
| IW012 | Type of an element variable of an insert pattern | The open node or edge reference type. | `api::tests::values::items::patterns_writes_and_evaluation` |
| IW014 | Visually confusable strings | None but equal ones, so 42004 is never raised. | `api::tests::values::items::texts_names_and_strings` |
| IW015 | Automatic creation of directories | A new database has the root directory, the schema `/public` and the graph `/public/lpg`. Other directories are created through the Rust API. | `api::tests::values::items::sessions_and_outcomes` |
| IW016 | Automatic population of a schema | None: a new schema is empty. | `api::tests::values::items::patterns_writes_and_evaluation` |
| IW017 | Concatenation of unnormalised strings | The code points of the first operand, then those of the second. | `api::tests::values::items::texts_names_and_strings` |
| IW018 | Casts that lpg generates | None. A site of a declared type adjusts a value to its length, scale or precision, and refuses one of another type. | `api::tests::values::items::types_and_constructed_values`; `api::tests::values::sites::every_site_takes_a_value_by_one_rule` |
| IW019 | Common supertype | The member that encompasses the others, else the closed union of the members. | `api::tests::values::unions::a_union_has_one_form` |
| IW021 | Order of the types | The order of Neo4j, with the types it lacks beside those they resemble (TS-21). | `api::tests::values::unions::a_union_has_one_form`; `src/types/value_type.rs` `in precedence order (IW021)` |
| IW022 | A NULL that is not assigned to its site | A property set to NULL is removed. A missing `NOT NULL` property fails with G2000 at the end of the statement, and a NULL for another `NOT NULL` site with 22004. | `api::tests::values::items::types_and_constructed_values`; `query::exec::feature_tests::a_closed_graph_requires_its_properties`; `api::tests::values::sites::every_site_takes_a_value_by_one_rule` |
| IW023 | Canonical form of an identifier | Its characters, after the escapes of a delimited identifier are resolved; neither case-folded nor trimmed. | `api::tests::values::items::texts_names_and_strings` |
| IW025 | Catalog-modifying procedures under transaction control | All of them, any number in one transaction. | `api::tests::values::items::patterns_writes_and_evaluation` |

## Implementation-dependent items

The standard leaves 20 more items to the implementation without asking it to document them. The behaviour below is that of this version. An application must not rely on it, and a later version may change it.

| Item | Subject | What lpg does | Where it shows |
|---|---|---|---|
| UA001 | Interaction of several environments | None: each open database has its own transactions, and one process at a time holds a database. | `api::tests::api::two_databases_are_independent_handles`; `storage::engine::tests::lock_deleted_under_an_open_handle_refuses_a_second_open` |
| UA002 | Diagnostic information for several conditions | Given: the primary object, the warnings, and the causes of an error, each with its record. | `api::tests::statuses::a_failure_and_its_record` |
| UA004 | An exception in an inessential part | `AND`, `OR`, `CASE` and `COALESCE` evaluate from left to right and stop when the result is known, so a later part raises nothing. The conjuncts of the condition of a pattern may run in another order, so one of them may raise an exception for a row that another excludes. | `api::tests::values::items::patterns_writes_and_evaluation`; `src/query/plan/mod.rs` `each conjunct of a pattern is placed right` |
| UA005 | Paths that an ANY search keeps | The first that the search finds. Which they are is not guaranteed. | `query::exec::path_tests::selectors_return_the_paths_gql_defines` |
| UA006 | Paths probed after the search has enough | None that the answer does not need. | `query::exec::row_error_tests::a_shortest_search_fails_only_for_a_path_it_needs` |
| UA007 | Rollback of a transaction that cannot go on | A transaction that would close a cycle of waits fails with 50N05 and is rolled back; the others go on. | `query::exec::write_delete_tests::two_upgrades_to_a_label_change_end_by_deadlock_detection` |
| US001 | Order of the rows without ORDER BY | That in which the plan produces them. It is not guaranteed. | `src/query/exec/mod.rs` `fn next_batch` |
| US005 | Order of paths of equal length | That in which the search finds them. It is not guaranteed. | `query::exec::path_tests::selectors_return_the_paths_gql_defines` |
| US006 | Order of peers in a sort | That of the input of the sort, also when the sort spills or keeps only the rows of a LIMIT. | `api::tests::values::items::patterns_writes_and_evaluation`; `src/query/exec/ops.rs` `so equal keys keep the input` |
| US007 | Order of items whose comparison is unknown | There are none: a sort uses a total order over all values. | `api::tests::values::items::patterns_writes_and_evaluation`; `types::tests::key_bytes_sort_in_the_approved_order` |
| US008 | Order of evaluation of expressions | The operands of an expression from left to right. A constant part is evaluated once, before the statement runs; when it fails it is evaluated in its place. | `api::tests::values::items::patterns_writes_and_evaluation`; `query::expr::tests::constant_folding_replaces_constant_calls_and_keeps_failing_ones` |
| US009 | Time of the request timestamp | When the statement starts to run, once for the whole statement. | `api::tests::values::items::patterns_writes_and_evaluation`; `src/query/exec/mod.rs` `now: crate::types::temporal::now()` |
| UV001 | Value of an object identifier | A 64-bit number from one counter of the database, never used again. | `src/storage/graph.rs` `core().ids.element()` |
| UV003 | Expression whose evaluation raises 22G12 | None: lpg raises 22G03, which the insert gives the same name. | `src/test_support/conformance/conditions.rs` `lpg raises 22G03, as Neo4j does` |
| UV004 | Value of `ELEMENT_ID` | The decimal digits of the identifier of UV001; the same for the life of the element. | `api::tests::values::items::patterns_writes_and_evaluation`; `src/query/expr/graph.rs` `Value::string(&id.to_string())` |
| UV005 | Physical representation of a value | The record encoding of the on-disk format (TS-21). | `types::tests::every_type_round_trips_through_the_record_encoding` |
| UV007 | Declared type of an intermediate result | None: each value carries its own type. | `query::binder::type_tests::the_types_agree_with_their_values` |
| UV009 | Value chosen among several assignments | None is chosen: IA017. | `api::tests::values::items::patterns_writes_and_evaluation` |
| UV014 | Start datetime of an interval subtraction | None: durations are subtracted component by component, and never converted to a scalar. | `api::tests::values::items::numbers_and_times` |
| UW001 | Primary object among several exceptions | The first exception raised: the statement stops there. | `api::tests::values::items::patterns_writes_and_evaluation` |

## Limits of this statement

- **The text of the standard is not available to the project** ([OQ-005](functional-spec/open-questions.md#oq-005)). The statement rests on the electronic inserts that ISO publishes with the standard (the features, the conditions, the items above and the BNF), on `GQL.g4`, and on the scenarios of gql-compat and opengql/tck. The Syntax Rules, General Rules and Conformance Rules were not read, so the statement cannot say that `lpg` follows each of them.
- **Which constructs are mandatory is an assumption**: the rule used under "Minimum conformance" is that of gql-compat, not a text of ISO.
- **Some rules are the project's own choice**, because no source that it could read states them, or its sources disagree. They may differ from the text of the standard:
  - One composite query has one set operator: `a UNION b EXCEPT c` fails with 42000, although `GQL.g4` accepts it. `ALL` and `DISTINCT` make two operators of one, and `OTHERWISE` counts as one. Braces around a part make it a query of its own.
  - A statement of a program sees the catalog as the statements before it left it.
  - `DROP … IF EXISTS` of a name that an object of another kind holds drops nothing and succeeds with a warning.
  - `CREATE GRAPH TYPE t AS COPY OF u` creates a graph type. By the lowest alternative of `GQL.g4` it would create a graph named `TYPE`.
  - `USE` ends with its statement, so a statement after `NEXT` does not keep it. In a later part of one statement, `CURRENT_GRAPH` means the graph in use where the statement starts.
  - The clauses of a `SELECT` after a `FROM` with several graphs read the last of them, as `FILTER` and `RETURN` do after the same parts written with `USE`.
  - `SET`, `REMOVE` and `DELETE` of an element of another graph than the one in use fail with 22G03.
  - A pattern that names a variable to which `FOR`, `LET` or an earlier statement gave an element joins with that element. One of another graph matches nothing.
  - A path pattern with `ANY` or `SHORTEST` shares only the variables of its end nodes with other patterns and earlier statements. Any other shared variable fails with 42000.
  - A condition inside a path pattern with `ANY` or `SHORTEST` may read a variable of another path pattern: the paths are then chosen for each value of it. Two such path patterns that read each other's variables fail with 42000, because each choice would need the other first. A second name of a node, `x` in `(a) ((x)-[]->())`, belongs to the path patterns that declare it, also where another one binds the same node as `a`. The source is the same paper as below, which solves each path pattern on its own before the join.
  - Two operands of `|` that give the same path with the same variables give one row; those of `|+|` give a row each, and so does one operand of `|+|` taken at different places of the path. The source is the paper of the designers of the pattern language, not the standard.
  - A path pattern gives one row for each path and each binding of its variables, and not one for each way to divide the path among its quantifiers: `->{1,2}->{1,2}` matches a path of three edges once, although it is one edge and then two, and two and then one (section 6 of "Graph Pattern Matching in GQL and SQL/PGQ", SIGMOD 2022). Neo4j gives a row for each way. The variable of a quantifier in a quantifier is a list of lists, so two divisions that give different lists are two rows: `((-[e]->){1,2}){2}` matches three edges twice.
  - Two record constructors with different fields fail with 22G0U when they are compared directly. Records that variables or parameters hold are compared by field: the answer is FALSE.
  - The test `api::tests::values::items::rules_that_the_project_chose` has a case for each of these rules. [TS-19 and TS-20](technical-spec/query-engine.md) give their sources.
- **No organisation certifies GQL implementations** as far as the project knows, and nobody outside the project has checked this statement.
- **A test proves what it runs.** The scenarios and tests named here are the evidence; they do not cover every combination of features.
