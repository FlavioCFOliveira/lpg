# Translated from gql-compat @ 9de1991 (https://github.com/tamnd/gql-compat),
# corpus/suite/20-optional-query.yaml, licensed Apache-2.0 (LICENSE-gql-compat in this
# directory; gql-compat states no copyright notice and has no NOTICE file).
# Changed: the cases are rewritten as scenarios of lpg's conformance runner,
# with their fixtures as INSERT statements, by
# docs/evidence/lab-sprint-3/gqlcompat_translate.py. Do not edit by hand.

Feature: gql-compat 20-optional-query

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq01/use-current-graph (ISO subclauses 16.2, 4.10.4.4)
  @GQ01 @clause-16.2
  Scenario: [optional/gq01/use-current-graph] A use graph clause selects the graph a linear query statement runs against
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
      USE CURRENT_PROPERTY_GRAPH
      MATCH (p:Person)
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq01/use-home-graph (ISO subclauses 16.2)
  @GQ01 @clause-16.2 @clause-17.2
  Scenario: [optional/gq01/use-home-graph] A use graph clause names the home graph as well as the current one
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
      USE HOME_PROPERTY_GRAPH
      MATCH (p:Person)
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq01/use-before-each-statement (ISO subclauses 16.2)
  @GQ01 @clause-16.2
  Scenario: [optional/gq01/use-before-each-statement] A use graph clause may be written again in front of a later statement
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
      USE CURRENT_PROPERTY_GRAPH
      MATCH (p:Person)
      USE CURRENT_PROPERTY_GRAPH
      MATCH (p)-[:KNOWS]->(q:Person)
      RETURN p.name AS knower, q.name AS known
      """
    Then the result should be, in any order:
      | knower  | known   |
      | 'Alice' | 'Bob'   |
      | 'Alice' | 'Carol' |
      | 'Bob'   | 'Carol' |
      | 'Carol' | 'Dave'  |
      | 'Dave'  | 'Erin'  |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq01/use-before-a-result-statement (ISO subclauses 16.2)
  @GQ01 @clause-16.2
  Scenario: [optional/gq01/use-before-a-result-statement] A use graph clause may stand in front of a result statement with nothing between them
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      USE CURRENT_PROPERTY_GRAPH
      RETURN 1 AS one
      """
    Then the result should be, in order:
      | one |
      | 1   |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq01/use-before-a-nested-query (ISO subclauses 16.2)
  @GQ01 @clause-16.2
  Scenario: [optional/gq01/use-before-a-nested-query] A use graph clause may focus a whole nested query at once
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
      USE CURRENT_PROPERTY_GRAPH { MATCH (p:Person) RETURN COUNT(*) AS n }
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq02/otherwise (ISO subclauses 14.1)
  @GQ02 @clause-14.1 @clause-14.2
  Scenario: [optional/gq02/otherwise] OTHERWISE evaluates its right operand only when the left yields no records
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
      MATCH (x:Nonexistent)
      RETURN x.name AS name
      OTHERWISE
      MATCH (p:Person)
      WHERE p.age = 55
      RETURN p.name AS name
      """
    Then the result should be, in any order:
      | name   |
      | 'Erin' |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq03/union-distinct (ISO subclauses 14.1, 14.2)
  @GQ03 @clause-14.1 @clause-14.2
  Scenario: [optional/gq03/union-distinct] UNION without a set quantifier removes duplicates across the operands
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
      WHERE p.city = 'Berlin'
      RETURN p.name AS name
      UNION
      MATCH (p:Person)
      WHERE p.age > 30
      RETURN p.name AS name
      """
    Then the result should be, in any order:
      | name    |
      | 'Alice' |
      | 'Carol' |
      | 'Erin'  |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq03/union-all (ISO subclauses 14.2)
  @GQ03 @clause-14.2
  Scenario: [optional/gq03/union-all] UNION ALL keeps the duplicates UNION removes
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
      WHERE p.city = 'Berlin'
      RETURN p.name AS name
      UNION ALL
      MATCH (p:Person)
      WHERE p.age > 30
      RETURN p.name AS name
      """
    Then the result should be, in any order:
      | name    |
      | 'Alice' |
      | 'Carol' |
      | 'Alice' |
      | 'Carol' |
      | 'Erin'  |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq03/union-all-of-a-value-and-a-null (ISO subclauses 14.2, 22.19, 4.17.4.3)
  @GQ03 @clause-14.2
  Scenario: [optional/gq03/union-all-of-a-value-and-a-null] A union column filled from an integer and from a null is one column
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
      RETURN 1 AS v
      UNION ALL
      RETURN NULL AS v
      """
    Then the result should be, in any order:
      | v    |
      | 1    |
      | null |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq04/except-distinct (ISO subclauses 14.2)
  @GQ04 @clause-14.2
  Scenario: [optional/gq04/except-distinct] EXCEPT DISTINCT subtracts the right operand's records from the left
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
      EXCEPT DISTINCT
      MATCH (p:Person)
      WHERE p.city = 'Berlin'
      RETURN p.name AS name
      """
    Then the result should be, in any order:
      | name   |
      | 'Bob'  |
      | 'Dave' |
      | 'Erin' |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq05/except-all (ISO subclauses 14.2)
  @GQ05 @clause-14.2
  Scenario: [optional/gq05/except-all] EXCEPT ALL subtracts records one occurrence at a time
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
      EXCEPT ALL
      MATCH (p:Person)
      WHERE p.city = 'Berlin'
      RETURN p.name AS name
      """
    Then the result should be, in any order:
      | name   |
      | 'Bob'  |
      | 'Dave' |
      | 'Erin' |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq06/intersect-distinct (ISO subclauses 14.2)
  @GQ06 @clause-14.2
  Scenario: [optional/gq06/intersect-distinct] INTERSECT DISTINCT keeps the records both operands produce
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
      WHERE p.age > 30
      RETURN p.name AS name
      INTERSECT DISTINCT
      MATCH (p:Person)
      WHERE p.city = 'Berlin'
      RETURN p.name AS name
      """
    Then the result should be, in any order:
      | name    |
      | 'Alice' |
      | 'Carol' |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq07/intersect-all (ISO subclauses 14.2)
  @GQ07 @clause-14.2
  Scenario: [optional/gq07/intersect-all] INTERSECT ALL keeps one occurrence per matching pair of occurrences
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
      WHERE p.age > 30
      RETURN p.name AS name
      INTERSECT ALL
      MATCH (p:Person)
      WHERE p.city = 'Berlin'
      RETURN p.name AS name
      """
    Then the result should be, in any order:
      | name    |
      | 'Alice' |
      | 'Carol' |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq08/filter-search-condition (ISO subclauses 14.6)
  @GQ08 @clause-14.6
  Scenario: [optional/gq08/filter-search-condition] A filter statement narrows a binding table between two other statements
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
      FILTER p.age > 40
      RETURN p.name AS name
      """
    Then the result should be, in any order:
      | name    |
      | 'Carol' |
      | 'Erin'  |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq08/filter-where-clause (ISO subclauses 14.6)
  @GQ08 @clause-14.6 @clause-16.13
  Scenario: [optional/gq08/filter-where-clause] A filter statement also takes the WHERE spelling of its condition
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
      FILTER WHERE p.city = 'Paris'
      RETURN p.name AS name
      """
    Then the result should be, in any order:
      | name   |
      | 'Bob'  |
      | 'Erin' |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq09/let-statement (ISO subclauses 14.7)
  @GQ09 @clause-14.7
  Scenario: [optional/gq09/let-statement] A let statement binds a computed value for the statements after it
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
      WHERE p.name = 'Bob'
      LET twice = p.age * 2
      RETURN twice AS v
      """
    Then the result should be, in order:
      | v  |
      | 54 |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq10/for-over-list (ISO subclauses 14.8)
  @GQ10 @clause-14.8 @clause-20.17
  Scenario: [optional/gq10/for-over-list] A for statement turns each element of a list into a record
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      FOR x IN [1, 2, 3]
      RETURN x AS v
      """
    Then the result should be, in any order:
      | v |
      | 1 |
      | 2 |
      | 3 |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq11/for-with-ordinality (ISO subclauses 14.8)
  @GQ11 @GQ10 @clause-14.8
  Scenario: [optional/gq11/for-with-ordinality] WITH ORDINALITY numbers the records a for statement produces from one
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      FOR x IN [10, 20]
      WITH ORDINALITY i
      RETURN x AS v, i AS n
      """
    Then the result should be, in any order:
      | v  | n |
      | 10 | 1 |
      | 20 | 2 |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq24/for-with-offset (ISO subclauses 14.8)
  @GQ24 @GQ10 @clause-14.8
  Scenario: [optional/gq24/for-with-offset] WITH OFFSET numbers the records a for statement produces from zero
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      FOR x IN [10, 20]
      WITH OFFSET i
      RETURN x AS v, i AS n
      """
    Then the result should be, in any order:
      | v  | n |
      | 10 | 0 |
      | 20 | 1 |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq23/for-over-binding-table (ISO subclauses 14.8, 11.2)
  @GQ23 @GQ10 @GE05 @clause-11.2 @clause-14.8 @clause-17.7
  Scenario: [optional/gq23/for-over-binding-table] A for statement over a binding table turns each row into a record
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    And parameters are:
      | t | TABLE {columns: ['id'], rows: [[1], [2]]} |
    When executing query:
      """
      FOR r IN $$t
      RETURN r.id AS v
      """
    Then the result should be, in any order:
      | v |
      | 1 |
      | 2 |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq12/offset (ISO subclauses 14.9, 16.19)
  @GQ12 @clause-14.9 @clause-16.19
  Scenario: [optional/gq12/offset] An offset clause discards the first records of an ordered result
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
      ORDER BY name
      OFFSET 2
      """
    Then the result should be, in order:
      | name    |
      | 'Carol' |
      | 'Dave'  |
      | 'Erin'  |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq13/limit (ISO subclauses 14.9, 16.18)
  @GQ13 @clause-14.9 @clause-16.18
  Scenario: [optional/gq13/limit] A limit clause caps the number of records returned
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
      ORDER BY name
      LIMIT 2
      """
    Then the result should be, in order:
      | name    |
      | 'Alice' |
      | 'Bob'   |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq13/offset-and-limit (ISO subclauses 14.9)
  @GQ12 @GQ13 @clause-14.9 @clause-16.18 @clause-16.19
  Scenario: [optional/gq13/offset-and-limit] An offset and a limit clause together take a window of an ordered result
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
      ORDER BY name
      OFFSET 1
      LIMIT 2
      """
    Then the result should be, in order:
      | name    |
      | 'Bob'   |
      | 'Carol' |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq14/complex-sort-key (ISO subclauses 16.17)
  @GQ14 @clause-16.17
  Scenario: [optional/gq14/complex-sort-key] A sort key may be an expression rather than a bare column reference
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
      RETURN p.name AS name, p.age AS age
      ORDER BY age * -1, name
      """
    Then the result should be, in order:
      | name    | age |
      | 'Erin'  | 55  |
      | 'Carol' | 41  |
      | 'Alice' | 34  |
      | 'Bob'   | 27  |
      | 'Dave'  | 27  |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq15/group-by (ISO subclauses 16.15)
  @GQ15 @clause-16.15
  Scenario: [optional/gq15/group-by] An explicit group by clause groups a return statement body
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
      RETURN p.city AS city, COUNT(*) AS n
      GROUP BY p.city
      """
    Then the result should be, in any order:
      | city     | n |
      | 'Berlin' | 2 |
      | 'Paris'  | 2 |
      | 'Lisbon' | 1 |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq15/group-by-a-bound-variable (ISO subclauses 16.15)
  @GQ09 @GQ15 @clause-16.15
  Scenario: [optional/gq15/group-by-a-bound-variable] A grouping element names a bound variable and not an expression over one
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
      LET city = p.city
      RETURN city AS city, COUNT(*) AS n
      GROUP BY city
      """
    Then the result should be, in any order:
      | city     | n |
      | 'Berlin' | 2 |
      | 'Paris'  | 2 |
      | 'Lisbon' | 1 |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq15/empty-grouping-set (ISO subclauses 16.15)
  @GQ15 @clause-16.15
  Scenario: [optional/gq15/empty-grouping-set] An empty grouping set makes the whole binding table one group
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
      RETURN COUNT(*) AS n
      GROUP BY ()
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq16/pre-projection-sort-key (ISO subclauses 16.17)
  @GQ16 @clause-16.10 @clause-16.17
  Scenario: [optional/gq16/pre-projection-sort-key] A sort key may name a variable bound before the projection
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
      RETURN p.name AS who
      ORDER BY p.name
      """
    Then the result should be, in order:
      | who     |
      | 'Alice' |
      | 'Bob'   |
      | 'Carol' |
      | 'Dave'  |
      | 'Erin'  |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq18/scalar-subquery (ISO subclauses 20.6)
  @GQ18 @clause-20.6
  Scenario: [optional/gq18/scalar-subquery] A value query expression uses a whole query as one scalar value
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
      RETURN VALUE { MATCH (p:Person) RETURN COUNT(*) } AS total
      """
    Then the result should be, in order:
      | total |
      | 5     |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq18/correlated-scalar-subquery (ISO subclauses 20.6)
  @GQ18 @clause-20.6
  Scenario: [optional/gq18/correlated-scalar-subquery] A value query expression reads a variable of the query it stands in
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
      WHERE VALUE { MATCH (q:Person) WHERE q.name = p.name RETURN COUNT(*) } = 1
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq19/graph-pattern-yield (ISO subclauses 16.14)
  @GQ19 @clause-16.14
  Scenario: [optional/gq19/graph-pattern-yield] A yield clause on a graph pattern narrows which variables it exports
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
      MATCH (p:Person)-[:KNOWS]->(q:Person)
      YIELD q
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq19/graph-pattern-yield-two-items (ISO subclauses 16.14)
  @GQ19 @clause-16.14
  Scenario: [optional/gq19/graph-pattern-yield-two-items] A yield clause naming two variables is a list of yield items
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
      MATCH (p:Person)-[:KNOWS]->(q:Person)
      YIELD p, q
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq19/graph-pattern-yield-no-bindings (ISO subclauses 16.14)
  @GQ19 @clause-16.14
  Scenario: [optional/gq19/graph-pattern-yield-no-bindings] NO BINDINGS exports nothing from a pattern and keeps its rows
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
      MATCH (p:Person)-[:KNOWS]->(q:Person)
      YIELD NO BINDINGS
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq20/next-composition (ISO subclauses 9.2)
  @GQ20 @clause-9.2
  Scenario: [optional/gq20/next-composition] NEXT feeds one statement's binding table into the next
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
      WHERE p.age > 30
      RETURN p.name AS name
      NEXT
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 3 |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq20/next-yield (ISO subclauses 9.2)
  @GQ20 @clause-9.2 @clause-16.14
  Scenario: [optional/gq20/next-yield] A yield clause after NEXT chooses which columns the next statement sees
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
      WHERE p.age > 30
      RETURN p.name AS name, p.age AS age
      NEXT YIELD name AS who
      RETURN who
      """
    Then the result should be, in any order:
      | who     |
      | 'Alice' |
      | 'Carol' |
      | 'Erin'  |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq21/optional-match-block (ISO subclauses 14.4)
  @GQ21 @clause-14.4
  Scenario: [optional/gq21/optional-match-block] An OPTIONAL block over several match statements yields nulls when the block finds nothing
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
      WHERE p.name = 'Erin'
      OPTIONAL { MATCH (p)-[:KNOWS]->(q:Person) MATCH (q)-[:KNOWS]->(r:Person) }
      RETURN p.name AS name, r.name AS reach
      """
    Then the result should be, in order:
      | name   | reach |
      | 'Erin' | null  |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/gq22/exists-multiple-match (ISO subclauses 19.4)
  @GQ22 @clause-19.4
  Scenario: [optional/gq22/exists-multiple-match] An EXISTS predicate may hold a block of several match statements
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
      WHERE EXISTS { MATCH (p)-[:KNOWS]->(q:Person) MATCH (q)-[:KNOWS]->(r:Person) }
      RETURN p.name AS name
      """
    Then the result should be, in any order:
      | name    |
      | 'Alice' |
      | 'Bob'   |
      | 'Carol' |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/ga03/nulls-first (ISO subclauses 16.17)
  @GA03 @clause-16.17
  Scenario: [optional/ga03/nulls-first] NULLS FIRST puts the null values at the head of an ordered result
    Given an empty graph
    And having executed:
      """
      INSERT (p1:Maybe {id: 1, note: 'present'}),
             (p2:Maybe {id: 2, note: NULL})
      """
    When executing query:
      """
      MATCH (m:Maybe)
      RETURN m.note AS note
      ORDER BY note NULLS FIRST
      """
    Then the result should be, in order:
      | note      |
      | null      |
      | 'present' |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/ga03/nulls-last (ISO subclauses 16.17)
  @GA03 @clause-16.17
  Scenario: [optional/ga03/nulls-last] NULLS LAST puts the null values at the tail of an ordered result
    Given an empty graph
    And having executed:
      """
      INSERT (r1:Item {name: 'a', rank: 3}),
             (r2:Item {name: 'b', rank: NULL}),
             (r3:Item {name: 'c', rank: 1}),
             (r4:Item {name: 'd', rank: NULL}),
             (r5:Item {name: 'e', rank: 2})
      """
    When executing query:
      """
      MATCH (i:Item)
      RETURN i.rank AS rank, i.name AS name
      ORDER BY rank NULLS LAST, name
      """
    Then the result should be, in order:
      | rank | name |
      | 1    | 'c'  |
      | 2    | 'e'  |
      | 3    | 'a'  |
      | null | 'b'  |
      | null | 'd'  |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/ga03/nulls-first-among-values (ISO subclauses 16.17)
  @GA03 @clause-16.17
  Scenario: [optional/ga03/nulls-first-among-values] A null ordering places the nulls and leaves the values to the direction
    Given an empty graph
    And having executed:
      """
      INSERT (r1:Item {name: 'a', rank: 3}),
             (r2:Item {name: 'b', rank: NULL}),
             (r3:Item {name: 'c', rank: 1}),
             (r4:Item {name: 'd', rank: NULL}),
             (r5:Item {name: 'e', rank: 2})
      """
    When executing query:
      """
      MATCH (i:Item)
      RETURN i.rank AS rank, i.name AS name
      ORDER BY rank NULLS FIRST, name
      """
    Then the result should be, in order:
      | rank | name |
      | null | 'b'  |
      | null | 'd'  |
      | 1    | 'c'  |
      | 2    | 'e'  |
      | 3    | 'a'  |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/ga03/desc-nulls-first (ISO subclauses 16.17)
  @GA03 @clause-16.17
  Scenario: [optional/ga03/desc-nulls-first] A descending key with NULLS FIRST still leads with its nulls
    Given an empty graph
    And having executed:
      """
      INSERT (r1:Item {name: 'a', rank: 3}),
             (r2:Item {name: 'b', rank: NULL}),
             (r3:Item {name: 'c', rank: 1}),
             (r4:Item {name: 'd', rank: NULL}),
             (r5:Item {name: 'e', rank: 2})
      """
    When executing query:
      """
      MATCH (i:Item)
      RETURN i.rank AS rank, i.name AS name
      ORDER BY rank DESC NULLS FIRST, name
      """
    Then the result should be, in order:
      | rank | name |
      | null | 'b'  |
      | null | 'd'  |
      | 3    | 'a'  |
      | 2    | 'e'  |
      | 1    | 'c'  |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/ga07/order-by-discarded-variable (ISO subclauses 16.17)
  @GA07 @clause-16.17
  Scenario: [optional/ga07/order-by-discarded-variable] A sort key may read a value the projection discards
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
      ORDER BY p.age, p.name
      """
    Then the result should be, in order:
      | name    |
      | 'Bob'   |
      | 'Dave'  |
      | 'Alice' |
      | 'Carol' |
      | 'Erin'  |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/ge07/boolean-xor (ISO subclauses 20.20)
  @GE07 @clause-20.20
  Scenario: [optional/ge07/boolean-xor] XOR is true when exactly one operand is true
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN (TRUE XOR FALSE) AS a, (TRUE XOR TRUE) AS b
      """
    Then the result should be, in order:
      | a    | b     |
      | true | false |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/ge03/let-value-expression (ISO subclauses 20.5)
  @GE03 @clause-20.5
  Scenario: [optional/ge03/let-value-expression] A let value expression binds a variable inside one expression
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN LET x = 2 IN x * 3 END AS v
      """
    Then the result should be, in order:
      | v |
      | 6 |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/ge01/graph-reference-value-expression (ISO subclauses 11.1, 17.2)
  @GE01 @clause-11.1 @clause-17.2
  Scenario: [optional/ge01/graph-reference-value-expression] A graph reference is a value, and two references to one graph are equal
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CURRENT_PROPERTY_GRAPH = HOME_PROPERTY_GRAPH AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/ge04/graph-parameter (ISO subclauses 11.1, 16.2, 17.7)
  @GE04 @clause-11.1 @clause-16.2 @clause-17.7
  Scenario: [optional/ge04/graph-parameter] A graph passed in as a parameter says which graph the query runs against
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
    And parameters are:
      | g | GRAPH 'CURRENT_PROPERTY_GRAPH' |
    When executing query:
      """
      USE $$g
      MATCH (p:Person)
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/20-optional-query.yaml, case optional/ge08/reference-parameter-in-an-expression (ISO subclauses 11.1, 17.7)
  @GE08 @clause-11.1 @clause-17.7
  Scenario: [optional/ge08/reference-parameter-in-an-expression] A reference parameter is a value expression as well as a clause's graph
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    And parameters are:
      | g | GRAPH 'CURRENT_PROPERTY_GRAPH' |
    When executing query:
      """
      RETURN $$g = CURRENT_PROPERTY_GRAPH AS v
      """
    Then the result should be, in order:
      | v    |
      | true |
