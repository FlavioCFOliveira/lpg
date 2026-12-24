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
