# Translated from gql-compat @ 9de1991 (https://github.com/tamnd/gql-compat),
# corpus/suite/26-graph-types.yaml, licensed Apache-2.0 (LICENSE-gql-compat in this
# directory; gql-compat states no copyright notice and has no NOTICE file).
# Changed: the cases are rewritten as scenarios of lpg's conformance runner,
# with their fixtures as INSERT statements, by
# docs/evidence/lab-sprint-3/gqlcompat_translate.py. Do not edit by hand.

Feature: gql-compat 26-graph-types

  # gql-compat @ 9de1991, corpus/suite/26-graph-types.yaml, case optional/gg20/named-element-types (ISO subclauses 12.6, 18.1, 18.2, 18.5, 18.6, 4.13.1, 4.13.2.1, 4.13.2.2, 4.13.2.3)
  @GG20 @clause-12.6 @clause-18.1 @clause-18.2 @clause-18.5 @clause-18.6
  Scenario: [optional/gg20/named-element-types] An element type in a graph type may carry its own name
    Given an empty graph
    When executing query:
      """
      CREATE PROPERTY GRAPH TYPE gqlcompat_gg20 {
        NODE TYPE PersonType (:Person {name :: STRING})
      }
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/26-graph-types.yaml, case optional/gg20/named-edge-type-written-right-to-left (ISO subclauses 12.6, 18.3, 4.13.2.4)
  @GG20 @clause-12.6 @clause-18.3
  Scenario: [optional/gg20/named-edge-type-written-right-to-left] A named edge type may be written with the arrow pointing left
    Given an empty graph
    When executing query:
      """
      CREATE PROPERTY GRAPH TYPE gqlcompat_gg20_left {
        (a :Person),
        (b :Company),
        EDGE TYPE WorksAt (b)<-[:WORKS]-(a)
      }
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/26-graph-types.yaml, case optional/gg20/named-edge-type-written-undirected (ISO subclauses 12.6, 18.3, 4.13.2.4)
  @GG20 @clause-12.6 @clause-18.3
  Scenario: [optional/gg20/named-edge-type-written-undirected] A named edge type may be written with no direction at all
    Given an empty graph
    When executing query:
      """
      CREATE PROPERTY GRAPH TYPE gqlcompat_gg20_undirected {
        (a :Person),
        (b :Company),
        RELATIONSHIP TYPE NearTo (a)~[:NEAR]~(b)
      }
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/26-graph-types.yaml, case optional/gg20/node-type-written-as-a-phrase (ISO subclauses 12.6, 18.2, 18.4, 4.13.2.3)
  @GG20 @clause-12.6 @clause-18.2 @clause-18.4
  Scenario: [optional/gg20/node-type-written-as-a-phrase] A node type may be written as a phrase rather than as a pattern
    Given an empty graph
    When executing query:
      """
      CREATE PROPERTY GRAPH TYPE gqlcompat_gg20_phrase {
        NODE TYPE PersonType LABEL Person
      }
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/26-graph-types.yaml, case optional/gg20/edge-type-written-as-a-phrase-with-endpoints (ISO subclauses 12.6, 18.3, 18.4, 4.13.2.4)
  @GG20 @clause-12.6 @clause-18.3 @clause-18.4
  Scenario: [optional/gg20/edge-type-written-as-a-phrase-with-endpoints] An edge type may name its endpoints in a CONNECTING clause
    Given an empty graph
    When executing query:
      """
      CREATE PROPERTY GRAPH TYPE gqlcompat_gg20_connecting {
        (a :Person),
        (b :Company),
        DIRECTED EDGE TYPE WorksAt LABEL WORKS CONNECTING (a TO b)
      }
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/26-graph-types.yaml, case optional/gg20/endpoint-pair-written-right-to-left (ISO subclauses 12.6, 18.3, 4.13.2.4)
  @GG20 @clause-12.6 @clause-18.3
  Scenario: [optional/gg20/endpoint-pair-written-right-to-left] A CONNECTING clause may name its endpoints destination first
    Given an empty graph
    When executing query:
      """
      CREATE PROPERTY GRAPH TYPE gqlcompat_gg20_connecting_left {
        (a :Person),
        (b :Company),
        DIRECTED EDGE TYPE WorksAt LABEL WORKS CONNECTING (b <- a)
      }
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/26-graph-types.yaml, case optional/gg20/endpoint-pair-written-undirected (ISO subclauses 12.6, 18.3, 4.13.2.4)
  @GG20 @clause-12.6 @clause-18.3
  Scenario: [optional/gg20/endpoint-pair-written-undirected] A CONNECTING clause may name two endpoints with no direction
    Given an empty graph
    When executing query:
      """
      CREATE PROPERTY GRAPH TYPE gqlcompat_gg20_connecting_undirected {
        (a :Person),
        (b :Company),
        UNDIRECTED EDGE TYPE NearTo LABEL NEAR CONNECTING (a ~ b)
      }
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/26-graph-types.yaml, case optional/gg21/explicit-key-label-set (ISO subclauses 12.6, 18.2, 18.4, 4.13.2.6)
  @GG21 @clause-12.6 @clause-18.2 @clause-18.4
  Scenario: [optional/gg21/explicit-key-label-set] An element type may declare which of its labels identify it
    Given an empty graph
    When executing query:
      """
      CREATE PROPERTY GRAPH TYPE gqlcompat_gg21 {
        (:Person => :Employee {name :: STRING})
      }
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/26-graph-types.yaml, case optional/gg22/inferred-key-label-set (ISO subclauses 12.6, 18.2, 4.13.2.6)
  @GG22 @GG23 @clause-12.6 @clause-18.2
  Scenario: [optional/gg22/inferred-key-label-set] An element type with no declared key label set gets one anyway
    Given an empty graph
    When executing query:
      """
      CREATE PROPERTY GRAPH TYPE gqlcompat_gg22 {
        (:Person {name :: STRING})
      }
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/26-graph-types.yaml, case optional/gg23/property-typed-as-a-sized-integer (ISO subclauses 12.6, 18.5, 18.6, 18.7, 18.9)
  @GG22 @GG23 @clause-12.6 @clause-18.5 @clause-18.6 @clause-18.7 @clause-18.9
  Scenario: [optional/gg23/property-typed-as-a-sized-integer] A property type may name the width of its integer
    Given an empty graph
    When executing query:
      """
      CREATE PROPERTY GRAPH TYPE gqlcompat_gg23_ints {
        (:Person {
          a :: INT8, b :: INT16, c :: INT32, d :: INT64,
          e :: SMALLINT, f :: BIGINT,
          g :: UINT8, h :: UINT16, i :: UINT32, j :: UINT64,
          k :: USMALLINT, l :: UBIGINT
        })
      }
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/26-graph-types.yaml, case optional/gg23/property-typed-as-a-verbose-integer (ISO subclauses 12.6, 18.7, 18.9)
  @GG22 @GG23 @clause-12.6 @clause-18.7 @clause-18.9
  Scenario: [optional/gg23/property-typed-as-a-verbose-integer] A property type may spell INTEGER out in full
    Given an empty graph
    When executing query:
      """
      CREATE PROPERTY GRAPH TYPE gqlcompat_gg23_verbose {
        (:Person {
          a :: INTEGER8, b :: INTEGER16, c :: INTEGER32, d :: INTEGER64,
          e :: SMALL INTEGER, f :: INTEGER, g :: BIG INTEGER
        })
      }
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/26-graph-types.yaml, case optional/gg23/property-typed-as-a-temporal-instant (ISO subclauses 12.6, 18.7, 18.9)
  @GG22 @GG23 @clause-12.6 @clause-18.7 @clause-18.9
  Scenario: [optional/gg23/property-typed-as-a-temporal-instant] A property type may name a date, a local time or a local datetime
    Given an empty graph
    When executing query:
      """
      CREATE PROPERTY GRAPH TYPE gqlcompat_gg23_instants {
        (:Person {a :: DATE, b :: LOCAL TIME, c :: LOCAL DATETIME})
      }
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/26-graph-types.yaml, case optional/gg23/property-typed-as-a-zoned-instant (ISO subclauses 12.6, 18.7, 18.9)
  @GG22 @GG23 @clause-12.6 @clause-18.7 @clause-18.9
  Scenario: [optional/gg23/property-typed-as-a-zoned-instant] A property type may name an instant that carries a zone
    Given an empty graph
    When executing query:
      """
      CREATE PROPERTY GRAPH TYPE gqlcompat_gg23_zoned {
        (:Person {a :: ZONED DATETIME, b :: ZONED TIME})
      }
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/26-graph-types.yaml, case optional/gg23/property-typed-as-a-qualified-duration (ISO subclauses 12.6, 18.7, 18.9)
  @GG22 @GG23 @clause-12.6 @clause-18.7 @clause-18.9
  Scenario: [optional/gg23/property-typed-as-a-qualified-duration] A duration property type says which fields the duration spans
    Given an empty graph
    When executing query:
      """
      CREATE PROPERTY GRAPH TYPE gqlcompat_gg23_duration {
        (:Person {a :: DURATION(YEAR TO MONTH), b :: DURATION(DAY TO SECOND)})
      }
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/26-graph-types.yaml, case optional/gg23/property-typed-as-a-bounded-string (ISO subclauses 12.6, 18.7, 18.9)
  @GG22 @GG23 @clause-12.6 @clause-18.7 @clause-18.9
  Scenario: [optional/gg23/property-typed-as-a-bounded-string] A string property type may carry a length bound
    Given an empty graph
    When executing query:
      """
      CREATE PROPERTY GRAPH TYPE gqlcompat_gg23_bounded {
        (:Person {a :: STRING(1,5), b :: CHAR(3), c :: VARCHAR(10)})
      }
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/26-graph-types.yaml, case optional/gg24/two-node-types-with-one-label (ISO subclauses 12.6, 18.2, 4.13.2.7)
  @GG24 @clause-12.6 @clause-18.1 @clause-18.2 @clause-18.5
  Scenario: [optional/gg24/two-node-types-with-one-label] Relaxed structural consistency lets one label appear in two node types
    Given an empty graph
    When executing query:
      """
      CREATE PROPERTY GRAPH TYPE gqlcompat_gg24 {
        (:Person {name :: STRING}),
        (:Person {age :: INT})
      }
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/26-graph-types.yaml, case optional/gg25/two-edge-types-with-one-key-label (ISO subclauses 12.6, 18.3, 4.13.2.4)
  @GG25 @clause-12.6 @clause-18.3
  Scenario: [optional/gg25/two-edge-types-with-one-key-label] Relaxed key label uniqueness lets two edge types share a key label set
    Given an empty graph
    When executing query:
      """
      CREATE PROPERTY GRAPH TYPE gqlcompat_gg25 {
        (:Person)-[:KNOWS => :Nearby]->(:Person),
        (:Person)-[:KNOWS => :Distant]->(:Company)
      }
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/26-graph-types.yaml, case optional/gg22/edge-type-with-property-types (ISO subclauses 12.6, 18.3, 18.5, 18.6)
  @GG22 @GG23 @clause-12.6 @clause-18.3 @clause-18.5 @clause-18.6
  Scenario: [optional/gg22/edge-type-with-property-types] An edge type may declare properties of its own
    Given an empty graph
    When executing query:
      """
      CREATE PROPERTY GRAPH TYPE gqlcompat_edge_props {
        (:Person {name :: STRING}),
        (:Person)-[:KNOWS {since :: INT}]->(:Person)
      }
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/26-graph-types.yaml, case optional/gg26/one-property-name-two-types (ISO subclauses 12.6, 18.5, 18.6, 18.7, 4.13.2.5, 22.17)
  @GG26 @clause-12.6 @clause-18.5 @clause-18.6 @clause-18.7
  Scenario: [optional/gg26/one-property-name-two-types] Relaxed property value type consistency lets one property name take two types
    Given an empty graph
    When executing query:
      """
      CREATE PROPERTY GRAPH TYPE gqlcompat_gg26 {
        (:Person {code :: STRING}),
        (:Company {code :: INT})
      }
      """
    Then the statement succeeds
