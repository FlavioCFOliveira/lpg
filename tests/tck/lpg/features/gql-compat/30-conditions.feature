# Translated from gql-compat @ 9de1991 (https://github.com/tamnd/gql-compat),
# corpus/suite/30-conditions.yaml, licensed Apache-2.0 (LICENSE-gql-compat in this
# directory; gql-compat states no copyright notice and has no NOTICE file).
# Changed: the cases are rewritten as scenarios of lpg's conformance runner,
# with their fixtures as INSERT statements, by
# docs/evidence/lab-sprint-3/gqlcompat_translate.py. Do not edit by hand.

Feature: gql-compat 30-conditions

  # gql-compat @ 9de1991, corpus/suite/30-conditions.yaml, case condition/22012/division-by-zero (ISO subclauses 20.21, 4.8.4, 4.9.1, 4.9.2)
  @clause-20.21
  Scenario: [condition/22012/division-by-zero] Dividing by zero raises data exception, division by zero
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN 1 / 0 AS v
      """
    Then an exception condition should be raised: 22012

  # gql-compat @ 9de1991, corpus/suite/30-conditions.yaml, case condition/22012/modulus-by-zero (ISO subclauses 20.22)
  @clause-20.22
  Scenario: [condition/22012/modulus-by-zero] A modulus with a zero divisor is the same condition as a division
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN MOD(1, 0) AS v
      """
    Then an exception condition should be raised: 22012

  # gql-compat @ 9de1991, corpus/suite/30-conditions.yaml, case condition/42001/invalid-syntax (ISO subclauses 14.11)
  @clause-14.11
  Scenario: [condition/42001/invalid-syntax] A statement that is not in the grammar raises invalid syntax
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      MATCH (u:Solo) RETURN
      """
    Then an exception condition should be raised: 42001

  # gql-compat @ 9de1991, corpus/suite/30-conditions.yaml, case condition/42001/unbalanced-parenthesis (ISO subclauses 16.4)
  @clause-16.4
  Scenario: [condition/42001/unbalanced-parenthesis] An unterminated node pattern raises invalid syntax
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      MATCH (u:Solo
      RETURN 1 AS v
      """
    Then an exception condition should be raised: 42001

  # gql-compat @ 9de1991, corpus/suite/30-conditions.yaml, case condition/42002/unbound-variable (ISO subclauses 20.12, 20.2)
  @clause-20.2 @clause-20.12
  Scenario: [condition/42002/unbound-variable] Projecting a variable nothing bound raises invalid reference
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      MATCH (u:Solo)
      RETURN nothing AS v
      """
    Then an exception condition should be raised: 42002

  # gql-compat @ 9de1991, corpus/suite/30-conditions.yaml, case condition/42002/unbound-variable-in-predicate (ISO subclauses 16.13, 20.12, 19.2)
  @clause-16.13 @clause-19.2 @clause-20.12
  Scenario: [condition/42002/unbound-variable-in-predicate] A where clause naming an unbound variable is an invalid reference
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
      MATCH (p:Person)
      WHERE q.age > 30
      RETURN p.name AS name
      """
    Then an exception condition should be raised: 42002

  # gql-compat @ 9de1991, corpus/suite/30-conditions.yaml, case condition/42002/redeclared-variable (ISO subclauses 16.4, 16.7, 22.1)
  # Changed by lpg: expects 42000 with the cause 22N27 (invalid entity type) instead of 42002: a variable bound twice is 42000 (DECISION 326 on rmp #43), with a detailed cause (user decision 2026-10-11, DECISION 386 on rmp #52).
  @clause-16.4 @clause-16.7
  Scenario: [condition/42002/redeclared-variable] Binding one variable to two different element types is an invalid reference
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
      MATCH (p:Person)-[k:KNOWS]->(q:Person), (k:Person)
      RETURN p.name AS name
      """
    Then an exception condition should be raised: 42000 caused by 22N27

  # gql-compat @ 9de1991, corpus/suite/30-conditions.yaml, case condition/22g03/non-boolean-search-condition (ISO subclauses 19.1, 16.13)
  @clause-16.13 @clause-19.1
  Scenario: [condition/22g03/non-boolean-search-condition] A search condition that is not a boolean raises invalid value type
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
      MATCH (p:Person)
      WHERE p.age
      RETURN p.name AS name
      """
    Then an exception condition should be raised: 22G03

  # gql-compat @ 9de1991, corpus/suite/30-conditions.yaml, case condition/22g02/negative-limit (ISO subclauses 14.9)
  @clause-14.9 @clause-16.18
  Scenario: [condition/22g02/negative-limit] A negative LIMIT raises negative limit value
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
      MATCH (p:Person)
      RETURN p.name AS name
      LIMIT -1
      """
    Then an exception condition should be raised: 22G02

  # gql-compat @ 9de1991, corpus/suite/30-conditions.yaml, case condition/22g02/negative-offset (ISO subclauses 14.9)
  @clause-14.9 @clause-16.19
  Scenario: [condition/22g02/negative-offset] A negative OFFSET is the same condition as a negative limit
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
      MATCH (p:Person)
      RETURN p.name AS name
      OFFSET -1
      """
    Then an exception condition should be raised: 22G02

  # gql-compat @ 9de1991, corpus/suite/30-conditions.yaml, case condition/2201e/logarithm-of-zero (ISO subclauses 20.22)
  @clause-20.22
  Scenario: [condition/2201e/logarithm-of-zero] A natural logarithm of zero raises invalid argument for natural logarithm
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN LN(0) AS v
      """
    Then an exception condition should be raised: 2201E

  # gql-compat @ 9de1991, corpus/suite/30-conditions.yaml, case condition/2201f/power-with-invalid-arguments (ISO subclauses 20.22)
  @clause-20.22
  Scenario: [condition/2201f/power-with-invalid-arguments] Zero raised to a negative power raises invalid argument for power function
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN POWER(0, -1) AS v
      """
    Then an exception condition should be raised: 2201F

  # gql-compat @ 9de1991, corpus/suite/30-conditions.yaml, case condition/22018/invalid-character-value-for-cast (ISO subclauses 20.8)
  @clause-20.8
  Scenario: [condition/22018/invalid-character-value-for-cast] Casting a string that is not a number raises invalid character value for cast
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST('not a number' AS INT) AS v
      """
    Then an exception condition should be raised: 22018

  # gql-compat @ 9de1991, corpus/suite/30-conditions.yaml, case condition/22007/invalid-date-format (ISO subclauses 21.2)
  @clause-21.2
  Scenario: [condition/22007/invalid-date-format] A date literal that is not a date raises invalid date, time, or datetime format
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN DATE '2024-13-45' AS v
      """
    Then an exception condition should be raised: 22007

  # gql-compat @ 9de1991, corpus/suite/30-conditions.yaml, case condition/22g0h/invalid-duration-format (ISO subclauses 21.2)
  @clause-21.2
  Scenario: [condition/22g0h/invalid-duration-format] A duration literal that is not a duration raises invalid duration format
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN DURATION 'not a duration' AS v
      """
    Then an exception condition should be raised: 22G0H

  # gql-compat @ 9de1991, corpus/suite/30-conditions.yaml, case condition/22g0f/zero-paths-requested (ISO subclauses 16.6)
  @clause-16.6
  Scenario: [condition/22g0f/zero-paths-requested] Asking for zero shortest paths raises invalid number of paths or groups
    Given an empty graph
    And having executed:
      """
      INSERT (n0:Step {step: 0}),
             (n1:Step {step: 1}),
             (n2:Step {step: 2}),
             (n3:Step {step: 3}),
             (n4:Step {step: 4}),
             (n5:Step {step: 5}),
             (n0)-[:LINK]->(n1),
             (n1)-[:LINK]->(n2),
             (n2)-[:LINK]->(n3),
             (n3)-[:LINK]->(n4),
             (n4)-[:LINK]->(n5)
      """
    When executing query:
      """
      MATCH SHORTEST 0 (a:Step)-[:LINK]->{1,5}(b:Step)
      RETURN COUNT(*) AS n
      """
    Then an exception condition should be raised: 22G0F

  # gql-compat @ 9de1991, corpus/suite/30-conditions.yaml, case condition/g1001/delete-node-with-edges (ISO subclauses 13.5)
  @clause-13.5
  Scenario: [condition/g1001/delete-node-with-edges] Deleting a node that still has edges raises edges still exist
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
      MATCH (p:Person {name: 'Alice'})
      NODETACH DELETE p
      """
    Then an exception condition should be raised: G1001

  # gql-compat @ 9de1991, corpus/suite/30-conditions.yaml, case condition/22g0m/multiple-assignments-to-one-property (ISO subclauses 13.3)
  @clause-13.3
  Scenario: [condition/22g0m/multiple-assignments-to-one-property] Assigning the same property twice in one statement is a multiple assignment
    Given an empty graph
    And having executed:
      """
      INSERT (w1:Person {name: 'Ada', age: 36}),
             (w2:Person {name: 'Linus', age: 54})
      """
    When executing query:
      """
      MATCH (p:Person {name: 'Ada'})
      SET p.age = 1, p.age = 2
      RETURN p.age AS age
      """
    Then an exception condition should be raised: 22G0M

  # gql-compat @ 9de1991, corpus/suite/30-conditions.yaml, case condition/25g03/write-in-a-read-only-transaction (ISO subclauses 8.2)
  @clause-8.2
  Scenario: [condition/25g03/write-in-a-read-only-transaction] Writing inside a read-only transaction raises read-only GQL-transaction
    Given an empty graph
    And having executed:
      """
      START TRANSACTION READ ONLY
      """
    When executing query:
      """
      INSERT (:Person {name: 'Zoe'})
      """
    Then an exception condition should be raised: 25G03

  # gql-compat @ 9de1991, corpus/suite/30-conditions.yaml, case condition/01g11/null-eliminated-in-set-function (ISO subclauses 20.9)
  @clause-20.9
  Scenario: [condition/01g11/null-eliminated-in-set-function] An aggregate that discarded a null completes with a warning
    Given an empty graph
    And having executed:
      """
      INSERT (p1:Maybe {id: 1, note: 'present'}),
             (p2:Maybe {id: 2, note: NULL})
      """
    When executing query:
      """
      MATCH (m:Maybe)
      RETURN COUNT(m.note) AS n
      """
    Then the result should be, in order:
      | n |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/30-conditions.yaml, case condition/42002/diagnostic-record-names-the-subject (ISO subclauses 23.2, 20.12)
  # Changed by lpg: lpg's diagnostic record has the fields of the standard, OPERATION, OPERATION_CODE and CURRENT_SCHEMA, and a position (rmp #591); the subject is what the text holds at that position.
  @GA08 @clause-20.12
  Scenario: [condition/42002/diagnostic-record-names-the-subject] The record beside the status says which name the condition is about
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
      MATCH (p:Person)
      RETURN q.name AS name
      """
    Then an exception condition should be raised: 42002
    And the diagnostic record should hold:
      | subject      | q        |
      | subject_kind | variable |

  # gql-compat @ 9de1991, corpus/suite/30-conditions.yaml, case condition/42001/diagnostic-record-points-at-the-place (ISO subclauses 23.2)
  # Changed by lpg: a new session of lpg works in its home schema, `/public` (FR-SES-001), not in the root.
  @GA08
  Scenario: [condition/42001/diagnostic-record-points-at-the-place] The record beside a syntax error says where in the statement and in which schema
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      MATCH (u:Solo
      RETURN 1 AS v
      """
    Then an exception condition should be raised: 42001
    And the diagnostic record should hold:
      | position | true    |
      | schema   | /public |
