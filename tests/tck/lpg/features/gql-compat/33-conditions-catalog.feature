# Translated from gql-compat @ 9de1991 (https://github.com/tamnd/gql-compat),
# corpus/suite/33-conditions-catalog.yaml, licensed Apache-2.0 (LICENSE-gql-compat in this
# directory; gql-compat states no copyright notice and has no NOTICE file).
# Changed: the cases are rewritten as scenarios of lpg's conformance runner,
# with their fixtures as INSERT statements, by
# docs/evidence/lab-sprint-3/gqlcompat_translate.py. Do not edit by hand.

Feature: gql-compat 33-conditions-catalog

  # gql-compat @ 9de1991, corpus/suite/33-conditions-catalog.yaml, case condition/25g01/transaction-inside-a-transaction (ISO subclauses 8.1)
  @clause-8.1
  Scenario: [condition/25g01/transaction-inside-a-transaction] Starting a transaction inside one raises active GQL-transaction
    Given an empty graph
    And having executed:
      """
      START TRANSACTION
      """
    When executing query:
      """
      START TRANSACTION
      """
    Then an exception condition should be raised: 25G01

  # gql-compat @ 9de1991, corpus/suite/33-conditions-catalog.yaml, case condition/25g02/data-statement-after-a-catalog-statement (ISO subclauses 8.1, 12.4, 13.2)
  @clause-8.1 @clause-12.4 @clause-13.2
  Scenario: [condition/25g02/data-statement-after-a-catalog-statement] Mixing catalog and data statements in one transaction raises the mixing condition
    Given an empty graph
    And having executed:
      """
      START TRANSACTION
      """
    And having executed:
      """
      CREATE PROPERTY GRAPH gqlcompat_mixed ANY
      """
    When executing query:
      """
      INSERT (:Person {name: 'Mixed'})
      """
    Then an exception condition should be raised: 25G02

  # gql-compat @ 9de1991, corpus/suite/33-conditions-catalog.yaml, case condition/25g04/two-graphs-in-one-transaction (ISO subclauses 8.1, 16.2)
  @clause-8.1 @clause-11.1 @clause-16.2
  Scenario: [condition/25g04/two-graphs-in-one-transaction] Reading a second graph in one transaction raises accessing multiple graphs not supported
    Given an empty graph
    And having executed:
      """
      CREATE PROPERTY GRAPH gqlcompat_two_a ANY
      """
    And having executed:
      """
      CREATE PROPERTY GRAPH gqlcompat_two_b ANY
      """
    And having executed:
      """
      START TRANSACTION
      """
    And having executed:
      """
      USE gqlcompat_two_a MATCH (n) RETURN COUNT(*) AS n
      """
    When executing query:
      """
      USE gqlcompat_two_b MATCH (n) RETURN COUNT(*) AS n
      """
    Then an exception condition should be raised: 25G04

  # gql-compat @ 9de1991, corpus/suite/33-conditions-catalog.yaml, case condition/01g03/dropping-a-graph-that-is-not-there (ISO subclauses 12.5)
  @clause-12.5 @clause-12.7
  Scenario: [condition/01g03/dropping-a-graph-that-is-not-there] DROP GRAPH IF EXISTS on an absent graph completes with a warning
    Given an empty graph
    When executing query:
      """
      DROP PROPERTY GRAPH IF EXISTS gqlcompat_never_created
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/33-conditions-catalog.yaml, case condition/01g04/dropping-a-graph-type-that-is-not-there (ISO subclauses 12.7)
  @clause-12.7
  Scenario: [condition/01g04/dropping-a-graph-type-that-is-not-there] DROP GRAPH TYPE IF EXISTS on an absent graph type completes with a warning
    Given an empty graph
    When executing query:
      """
      DROP PROPERTY GRAPH TYPE IF EXISTS gqlcompat_never_created_type
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/33-conditions-catalog.yaml, case condition/g1002/edge-to-a-node-deleted-in-the-same-statement (ISO subclauses 13.2, 13.5)
  @clause-13.2 @clause-13.5
  Scenario: [condition/g1002/edge-to-a-node-deleted-in-the-same-statement] Inserting an edge to a deleted node raises endpoint node is deleted
    Given an empty graph
    And having executed:
      """
      INSERT (w1:Person {name: 'Ada', age: 36}),
             (w2:Person {name: 'Linus', age: 54})
      """
    When executing query:
      """
      MATCH (a:Person {name: 'Ada'}), (b:Person {name: 'Linus'})
      DETACH DELETE a
      INSERT (a)-[:KNOWS]->(b)
      """
    Then an exception condition should be raised: G1002

  # gql-compat @ 9de1991, corpus/suite/33-conditions-catalog.yaml, case condition/g1003/edge-to-a-node-from-another-graph (ISO subclauses 13.2, 16.2)
  @clause-13.2 @clause-16.2
  Scenario: [condition/g1003/edge-to-a-node-from-another-graph] Inserting an edge to a node of another graph raises endpoint node not in the working graph
    Given an empty graph
    And having executed:
      """
      CREATE PROPERTY GRAPH gqlcompat_far_a ANY
      """
    And having executed:
      """
      CREATE PROPERTY GRAPH gqlcompat_far_b ANY
      """
    And having executed:
      """
      USE gqlcompat_far_a INSERT (:Person {name: 'Far'})
      """
    And having executed:
      """
      USE gqlcompat_far_b INSERT (:Person {name: 'Near'})
      """
    When executing query:
      """
      USE gqlcompat_far_a MATCH (far:Person {name: 'Far'}) RETURN far
      NEXT USE gqlcompat_far_b MATCH (near:Person {name: 'Near'})
      INSERT (far)-[:KNOWS]->(near)
      """
    Then an exception condition should be raised: G1003 or 25G04
