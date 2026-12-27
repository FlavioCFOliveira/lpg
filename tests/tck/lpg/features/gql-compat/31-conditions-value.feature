# Translated from gql-compat @ 9de1991 (https://github.com/tamnd/gql-compat),
# corpus/suite/31-conditions-value.yaml, licensed Apache-2.0 (LICENSE-gql-compat in this
# directory; gql-compat states no copyright notice and has no NOTICE file).
# Changed: the cases are rewritten as scenarios of lpg's conformance runner,
# with their fixtures as INSERT statements, by
# docs/evidence/lab-sprint-3/gqlcompat_translate.py. Do not edit by hand.

Feature: gql-compat 31-conditions-value

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/22001/string-truncated-by-a-cast (ISO subclauses 18.9, 20.8)
  @clause-18.9 @clause-20.8
  Scenario: [condition/22001/string-truncated-by-a-cast] Casting a string longer than the target type raises string data, right truncation
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST('abcdef' AS STRING(3)) AS v
      """
    Then an exception condition should be raised: 22001

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/01004/string-truncated-to-spaces (ISO subclauses 18.9, 20.8)
  @clause-18.9 @clause-20.8
  Scenario: [condition/01004/string-truncated-to-spaces] Casting away trailing spaces completes with a warning
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST('abc   ' AS STRING(3)) AS v
      """
    Then the result should be, in order:
      | v     |
      | 'abc' |

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/22003/number-out-of-range-for-its-type (ISO subclauses 18.9, 20.8)
  @clause-18.9 @clause-20.8
  Scenario: [condition/22003/number-out-of-range-for-its-type] Casting a number the type cannot hold raises numeric value out of range
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(1000 AS INT8) AS v
      """
    Then an exception condition should be raised: 22003

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/22004/null-into-a-not-null-type (ISO subclauses 18.9, 20.8)
  @clause-18.9 @clause-20.8
  Scenario: [condition/22004/null-into-a-not-null-type] Casting null to a type declared NOT NULL raises null value not allowed
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(NULL AS INT NOT NULL) AS v
      """
    Then an exception condition should be raised: 22004

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/22008/datetime-past-the-end-of-the-calendar (ISO subclauses 20.26, 21.2)
  @clause-20.26 @clause-21.2
  Scenario: [condition/22008/datetime-past-the-end-of-the-calendar] Adding a day to the last representable date raises datetime field overflow
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN DATE '9999-12-31' + DURATION 'P1D' AS v
      """
    Then an exception condition should be raised: 22008

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/22014/incompatible-temporal-units (ISO subclauses 20.26, 20.28)
  @clause-20.26 @clause-20.28
  Scenario: [condition/22014/incompatible-temporal-units] Adding hours to a date raises incompatible temporal instant unit groups
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN DATE '2024-01-01' + DURATION 'PT1H' AS v
      """
    Then an exception condition should be raised: 22G14

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/22011/negative-substring-length (ISO subclauses 20.24)
  @clause-20.24
  Scenario: [condition/22011/negative-substring-length] Asking for a negative number of characters raises substring error
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN LEFT('abc', -1) AS v
      """
    Then an exception condition should be raised: 22011

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/22015/duration-past-its-range (ISO subclauses 20.28, 21.2)
  @clause-20.28 @clause-21.2
  Scenario: [condition/22015/duration-past-its-range] Multiplying a duration past its range raises interval field overflow
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN DURATION 'P1Y' * 1000000000000000000 AS v
      """
    Then an exception condition should be raised: 22015

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/22027/trim-with-two-characters (ISO subclauses 20.24)
  @clause-20.24
  Scenario: [condition/22027/trim-with-two-characters] Trimming with a two character trim string raises trim error
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN TRIM(BOTH 'ab' FROM 'abcba') AS v
      """
    Then an exception condition should be raised: 22027

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/22g0b/list-longer-than-its-type (ISO subclauses 18.9, 20.8)
  @clause-18.9 @clause-20.8
  Scenario: [condition/22g0b/list-longer-than-its-type] Casting a list longer than the target type raises list data, right truncation
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST([1, 2, 3] AS LIST<INT>[2]) AS v
      """
    Then an exception condition should be raised: 22G0B or 2202F

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/22g0c/list-element-that-does-not-fit (ISO subclauses 18.9, 20.8)
  @clause-18.9 @clause-20.8 @clause-20.17
  Scenario: [condition/22g0c/list-element-that-does-not-fit] A list element the target type cannot hold raises list element error
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST([1, 'a'] AS LIST<INT>) AS v
      """
    Then an exception condition should be raised: 22G0C or 22018

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/22g03/cast-between-unrelated-types (ISO subclauses 18.9, 20.8)
  @clause-18.9 @clause-20.8
  Scenario: [condition/22g03/cast-between-unrelated-types] Casting a number to a date raises invalid value type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(1 AS DATE) AS v
      """
    Then an exception condition should be raised: 22G03

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/22g04/comparing-a-number-with-a-string (ISO subclauses 19.3)
  @clause-19.3
  Scenario: [condition/22g04/comparing-a-number-with-a-string] Comparing values of unrelated types raises values not comparable
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN (1 < 'a') AS v
      """
    Then an exception condition should be raised: 22G04

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/22g12/arithmetic-on-a-string (ISO subclauses 20.21)
  @clause-20.21
  Scenario: [condition/22g12/arithmetic-on-a-string] Adding a number to a string raises invalid value type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN 1 + 'a' AS v
      """
    Then an exception condition should be raised: 22G12 or 22G03

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/22g05/datetime-field-that-is-not-a-field (ISO subclauses 20.27, 20.18)
  @clause-20.18 @clause-20.27
  Scenario: [condition/22g05/datetime-field-that-is-not-a-field] A datetime constructor field ISO does not define raises invalid field name
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN DATE({yer: 2024, month: 1, day: 1}) AS v
      """
    Then an exception condition should be raised: 22G05

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/22g06/datetime-field-out-of-range (ISO subclauses 20.27)
  @clause-20.27
  Scenario: [condition/22g06/datetime-field-out-of-range] A thirteenth month raises invalid datetime function value
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN DATE({year: 2024, month: 13, day: 1}) AS v
      """
    Then an exception condition should be raised: 22G06

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/22g07/duration-field-that-is-not-a-field (ISO subclauses 20.29, 20.18)
  @clause-20.18 @clause-20.29
  Scenario: [condition/22g07/duration-field-that-is-not-a-field] A duration constructor field ISO does not define raises invalid field name
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN DURATION({yeas: 1}) AS v
      """
    Then an exception condition should be raised: 22G07

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/22g0u/records-with-different-fields (ISO subclauses 19.3, 20.18)
  @clause-19.3 @clause-20.18 @clause-20.19
  Scenario: [condition/22g0u/records-with-different-fields] Comparing records with different field names raises record fields do not match
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN ({a: 1} = {b: 1}) AS v
      """
    Then an exception condition should be raised: 22G0U

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/22g0y/record-missing-a-field-its-type-declares (ISO subclauses 18.10, 20.8, 20.18)
  @clause-18.10 @clause-20.8 @clause-20.18
  Scenario: [condition/22g0y/record-missing-a-field-its-type-declares] Casting a record that lacks a declared field raises record data, field missing
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST({a: 1} AS RECORD { a :: INT, b :: INT }) AS v
      """
    Then an exception condition should be raised: 22G0Y

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/22g0x/record-field-of-the-wrong-type (ISO subclauses 18.10, 20.8, 20.18)
  @clause-18.10 @clause-20.8 @clause-20.18
  Scenario: [condition/22g0x/record-field-of-the-wrong-type] A record field the declared type cannot hold raises record data, field unassignable
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST({a: 'x'} AS RECORD { a :: INT }) AS v
      """
    Then an exception condition should be raised: 22G0X

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/22g0v/node-cast-to-an-edge-reference (ISO subclauses 18.9, 20.8)
  @clause-18.9 @clause-20.8
  Scenario: [condition/22g0v/node-cast-to-an-edge-reference] Casting a node to an edge reference raises reference value, invalid base type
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
      RETURN CAST(p AS ANY EDGE) AS v
      """
    Then an exception condition should be raised: 22G0V

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/22g0w/node-cast-to-a-label-it-does-not-have (ISO subclauses 18.2, 18.9, 20.8)
  @clause-18.2 @clause-18.9 @clause-20.8
  Scenario: [condition/22g0w/node-cast-to-a-label-it-does-not-have] Casting a node to a reference type it does not satisfy raises invalid constrained type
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
      RETURN CAST(p AS NODE :Company) AS v
      """
    Then an exception condition should be raised: 22G0W

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/22g0z/path-whose-edge-joins-other-nodes (ISO subclauses 20.14)
  @clause-20.14
  Scenario: [condition/22g0z/path-whose-edge-joins-other-nodes] A constructed path whose edge does not join its nodes raises malformed path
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
      MATCH (a:Step {step: 0})-[e:LINK]->(b:Step {step: 1})-[:LINK]->(c:Step {step: 2})
      RETURN PATH [b, e, c] AS p
      """
    Then an exception condition should be raised: 22G0Z

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/22g10/path-longer-than-the-implementation-holds (ISO subclauses 20.14)
  @clause-20.14
  Scenario: [condition/22g10/path-longer-than-the-implementation-holds] A constructed path longer than the implementation supports raises path data, right truncation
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
      MATCH (a:Step {step: 0})-[e1:LINK]->(b:Step)-[e2:LINK]->(c:Step)
      RETURN PATH [a, e1, b, e2, c] AS p
      """
    Then an exception condition should be raised: 22G10

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/22g11/property-of-a-node-just-deleted (ISO subclauses 13.5, 20.11)
  @clause-13.5 @clause-20.11
  Scenario: [condition/22g11/property-of-a-node-just-deleted] Reading a property of a deleted node raises reference value, referent deleted
    Given an empty graph
    And having executed:
      """
      INSERT (w1:Person {name: 'Ada', age: 36}),
             (w2:Person {name: 'Linus', age: 54})
      """
    When executing query:
      """
      MATCH (p:Person {name: 'Ada'})
      DETACH DELETE p
      RETURN p.name AS name
      """
    Then an exception condition should be raised: 22G11

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/22g13/group-variable-used-as-one-value (ISO subclauses 16.11, 20.11)
  @clause-16.11 @clause-20.11
  Scenario: [condition/22g13/group-variable-used-as-one-value] A group variable where one value is required raises invalid group variable value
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
      MATCH (a:Step {step: 0})-[e:LINK]->{2,3}(b:Step)
      RETURN e.step AS v
      """
    Then an exception condition should be raised: 22G13

  # gql-compat @ 9de1991, corpus/suite/31-conditions-value.yaml, case condition/00001/insert-returns-no-result (ISO subclauses 13.2)
  @clause-13.2 @clause-16.5
  Scenario: [condition/00001/insert-returns-no-result] A statement with nothing to return completes with an omitted result
    Given an empty graph
    When executing query:
      """
      INSERT (:Person {name: 'Zoe'})
      """
    Then the result should be empty
