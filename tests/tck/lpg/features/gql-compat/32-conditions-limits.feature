# Translated from gql-compat @ 9de1991 (https://github.com/tamnd/gql-compat),
# corpus/suite/32-conditions-limits.yaml, licensed Apache-2.0 (LICENSE-gql-compat in this
# directory; gql-compat states no copyright notice and has no NOTICE file).
# Changed: the cases are rewritten as scenarios of lpg's conformance runner,
# with their fixtures as INSERT statements, by
# docs/evidence/lab-sprint-3/gqlcompat_translate.py. Do not edit by hand.

Feature: gql-compat 32-conditions-limits

  # gql-compat @ 9de1991, corpus/suite/32-conditions-limits.yaml, case condition/22g0n/node-with-no-labels (ISO subclauses 13.2, 18.4)
  @clause-13.2 @clause-18.4
  Scenario: [condition/22g0n/node-with-no-labels] A node with no labels raises the node label minimum where there is one
    Given an empty graph
    When executing query:
      """
      INSERT ()
      """
    Then an exception condition should be raised: 22G0N or 42009

  # gql-compat @ 9de1991, corpus/suite/32-conditions-limits.yaml, case condition/22g0q/edge-with-no-labels (ISO subclauses 13.2, 18.4)
  @clause-13.2 @clause-18.4
  Scenario: [condition/22g0q/edge-with-no-labels] An edge with no labels raises the edge label minimum where there is one
    Given an empty graph
    And having executed:
      """
      INSERT (w1:Person {name: 'Ada', age: 36}),
             (w2:Person {name: 'Linus', age: 54})
      """
    When executing query:
      """
      MATCH (a:Person {name: 'Ada'}), (b:Person {name: 'Linus'})
      INSERT (a)-[]->(b)
      """
    Then an exception condition should be raised: 22G0Q or 42006

  # gql-compat @ 9de1991, corpus/suite/32-conditions-limits.yaml, case condition/42012/node-type-with-an-empty-key-label-set (ISO subclauses 12.6, 18.2)
  @clause-12.6 @clause-18.2
  Scenario: [condition/42012/node-type-with-an-empty-key-label-set] A node type with an empty key label set raises the key label minimum
    Given an empty graph
    When executing query:
      """
      CREATE PROPERTY GRAPH TYPE gqlcompat_keylabels_min {
        (=> :Narrow)
      }
      """
    Then an exception condition should be raised: 42012

  # gql-compat @ 9de1991, corpus/suite/32-conditions-limits.yaml, case condition/42014/edge-type-with-an-empty-key-label-set (ISO subclauses 12.6, 18.3)
  @clause-12.6 @clause-18.3
  Scenario: [condition/42014/edge-type-with-an-empty-key-label-set] An edge type with an empty key label set raises the key label minimum
    Given an empty graph
    When executing query:
      """
      CREATE PROPERTY GRAPH TYPE gqlcompat_edgekeys_min {
        (:Node)-[=> :Narrow]->(:Node)
      }
      """
    Then an exception condition should be raised: 42014

  # gql-compat @ 9de1991, corpus/suite/32-conditions-limits.yaml, case condition/42004/two-identifiers-that-look-the-same (ISO subclauses 16.4, 21.3)
  @clause-16.4 @clause-21.3
  Scenario: [condition/42004/two-identifiers-that-look-the-same] Two identifiers that differ only in script raise use of visually confusable identifiers
    Given an empty graph
    And having executed:
      """
      INSERT (a:Person {name: 'Alice', age: 34, city: 'Berlin'}),
             (b:Person {name: 'Bob', age: 27, city: 'Paris'}),
             (c:Person {name: 'Carol', age: 41, city: 'Berlin'}),
             (d:Person {name: 'Dave', age: 27, city: 'Lisbon'}),
             (e:Person {name: 'Erin', age: 55, city: 'Paris'}),
             (acme:Company {name: 'Acme', founded: 1993}),
             (globex:Company {name: 'Globex', founded: 2004}),
             (a)-[:KNOWS {since: 2015}]->(b),
             (b)-[:KNOWS {since: 2017}]->(c),
             (a)-[:KNOWS {since: 2019}]->(c),
             (c)-[:KNOWS {since: 2020}]->(d),
             (d)-[:KNOWS {since: 2021}]->(e),
             (a)-[:WORKS_AT {role: 'engineer'}]->(acme),
             (b)-[:WORKS_AT {role: 'analyst'}]->(acme),
             (c)-[:WORKS_AT {role: 'director'}]->(globex)
      """
    When executing query:
      """
      MATCH (a:Person), (а:Person)
      RETURN COUNT(*) AS n
      """
    Then an exception condition should be raised: 42004
