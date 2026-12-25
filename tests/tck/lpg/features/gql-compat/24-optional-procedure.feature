# Translated from gql-compat @ 9de1991 (https://github.com/tamnd/gql-compat),
# corpus/suite/24-optional-procedure.yaml, licensed Apache-2.0 (LICENSE-gql-compat in this
# directory; gql-compat states no copyright notice and has no NOTICE file).
# Changed: the cases are rewritten as scenarios of lpg's conformance runner,
# with their fixtures as INSERT statements, by
# docs/evidence/lab-sprint-3/gqlcompat_translate.py. Do not edit by hand.

Feature: gql-compat 24-optional-procedure

  # gql-compat @ 9de1991, corpus/suite/24-optional-procedure.yaml, case optional/gp01/inline-procedure (ISO subclauses 15.1, 15.2, 14.5, 9.2, 4.7.6, 4.10.2.1, 4.10.2.3)
  @GP01 @clause-9.1 @clause-9.2 @clause-14.5 @clause-15.1 @clause-15.2
  Scenario: [optional/gp01/inline-procedure] An inline procedure runs a nested query and yields its table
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
      CALL { MATCH (p:Person) RETURN p.name AS name }
      RETURN name AS name
      """
    Then the result should be, in any order:
      | name    |
      | 'Alice' |
      | 'Bob'   |
      | 'Carol' |
      | 'Dave'  |
      | 'Erin'  |

  # gql-compat @ 9de1991, corpus/suite/24-optional-procedure.yaml, case optional/gp02/implicit-variable-scope (ISO subclauses 15.2)
  @GP01 @GP02 @clause-15.2
  Scenario: [optional/gp02/implicit-variable-scope] Without a scope clause the outer variables are all in scope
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
      CALL { MATCH (p)-[:WORKS_AT]->(c:Company) RETURN c.name AS company }
      RETURN p.name AS name, company AS company
      """
    Then the result should be, in any order:
      | name    | company  |
      | 'Alice' | 'Acme'   |
      | 'Bob'   | 'Acme'   |
      | 'Carol' | 'Globex' |

  # gql-compat @ 9de1991, corpus/suite/24-optional-procedure.yaml, case optional/gp03/explicit-variable-scope (ISO subclauses 15.2)
  @GP01 @GP03 @clause-15.2
  Scenario: [optional/gp03/explicit-variable-scope] A scope clause names exactly which outer variables the body sees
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
      CALL (p) { MATCH (p)-[:WORKS_AT]->(c:Company) RETURN c.name AS company }
      RETURN p.name AS name, company AS company
      """
    Then the result should be, in any order:
      | name    | company  |
      | 'Alice' | 'Acme'   |
      | 'Bob'   | 'Acme'   |
      | 'Carol' | 'Globex' |

  # gql-compat @ 9de1991, corpus/suite/24-optional-procedure.yaml, case optional/gp03/empty-variable-scope (ISO subclauses 15.2)
  @GP01 @GP03 @clause-15.2
  Scenario: [optional/gp03/empty-variable-scope] An empty scope clause shuts every outer variable out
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
      CALL () { MATCH (c:Company) WHERE c.name = 'Acme' RETURN c.name AS company }
      RETURN p.name AS name, company AS company
      """
    Then the result should be, in any order:
      | name    | company |
      | 'Alice' | 'Acme'  |
      | 'Bob'   | 'Acme'  |
      | 'Carol' | 'Acme'  |
      | 'Dave'  | 'Acme'  |
      | 'Erin'  | 'Acme'  |

  # gql-compat @ 9de1991, corpus/suite/24-optional-procedure.yaml, case optional/gp05/value-variable-definition (ISO subclauses 9.2, 10.3, 4.10.4.2)
  @GP01 @GP05 @GP06 @GP17 @clause-9.2 @clause-10.3
  Scenario: [optional/gp05/value-variable-definition] A procedure body may open by defining a value variable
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
      CALL {
        VALUE threshold = 40
        MATCH (p:Person)
        WHERE p.age > threshold
        RETURN p.name AS name
      }
      RETURN name AS name
      """
    Then the result should be, in any order:
      | name    |
      | 'Carol' |
      | 'Erin'  |

  # gql-compat @ 9de1991, corpus/suite/24-optional-procedure.yaml, case optional/gp05/typed-value-variable-definition (ISO subclauses 10.3, 4.12.1, 4.12.3)
  @GP01 @GP05 @GP06 @GP17 @clause-10.3
  Scenario: [optional/gp05/typed-value-variable-definition] A value variable may declare its type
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
      CALL {
        VALUE threshold :: INT = 40
        MATCH (p:Person)
        WHERE p.age > threshold
        RETURN p.name AS name
      }
      RETURN name AS name
      """
    Then the result should be, in any order:
      | name    |
      | 'Carol' |
      | 'Erin'  |

  # gql-compat @ 9de1991, corpus/suite/24-optional-procedure.yaml, case optional/gp07/value-variable-from-a-subquery (ISO subclauses 10.3, 20.6)
  @GP01 @GP05 @GP07 @GP17 @clause-10.3 @clause-20.6
  Scenario: [optional/gp07/value-variable-from-a-subquery] A value variable may be initialized from a scalar subquery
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
      CALL {
        VALUE oldest = VALUE { MATCH (q:Person) RETURN MAX(q.age) }
        MATCH (p:Person)
        WHERE p.age = oldest
        RETURN p.name AS name
      }
      RETURN name AS name
      """
    Then the result should be, in any order:
      | name   |
      | 'Erin' |

  # gql-compat @ 9de1991, corpus/suite/24-optional-procedure.yaml, case optional/gp11/graph-variable-definition (ISO subclauses 10.1)
  @GP01 @GP11 @GP12 @GP17 @clause-10.1
  Scenario: [optional/gp11/graph-variable-definition] A procedure body may bind a graph to a variable and then use it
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
      CALL {
        PROPERTY GRAPH g = CURRENT_PROPERTY_GRAPH
        USE g
        MATCH (p:Person)
        RETURN COUNT(*) AS n
      }
      RETURN n AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/24-optional-procedure.yaml, case optional/gp11/graph-variable-named-as-a-variable (ISO subclauses 11.1, 11.3, 10.1)
  @GP01 @GP11 @GP12 @GP17 @clause-10.1 @clause-11.1 @clause-11.3
  Scenario: [optional/gp11/graph-variable-named-as-a-variable] VARIABLE in front of a name says it is a variable and not a catalog object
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
      CALL {
        PROPERTY GRAPH g = CURRENT_PROPERTY_GRAPH
        USE VARIABLE g
        MATCH (p:Person)
        RETURN COUNT(*) AS n
      }
      RETURN n AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/24-optional-procedure.yaml, case optional/gp08/binding-table-variable-from-a-subquery (ISO subclauses 10.2, 11.2, 4.3.6)
  @GP01 @GP08 @GP10 @GP17 @clause-10.2 @clause-11.2
  Scenario: [optional/gp08/binding-table-variable-from-a-subquery] A procedure body may bind a nested query's table to a variable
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
      CALL {
        BINDING TABLE t = { MATCH (q:Person) WHERE q.age > 40 RETURN q.name AS name }
        FOR r IN t
        RETURN r.name AS name
      }
      RETURN name AS name
      """
    Then the result should be, in any order:
      | name    |
      | 'Carol' |
      | 'Erin'  |

  # gql-compat @ 9de1991, corpus/suite/24-optional-procedure.yaml, case optional/gp09/binding-table-variable-from-a-reference (ISO subclauses 10.2, 11.2)
  @GP01 @GP08 @GP09 @GP17 @clause-10.2 @clause-11.2
  Scenario: [optional/gp09/binding-table-variable-from-a-reference] A binding table variable may be initialized from another one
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
      CALL {
        BINDING TABLE older = { MATCH (q:Person) WHERE q.age > 40 RETURN q.name AS name }
        BINDING TABLE again = older
        FOR r IN again
        RETURN r.name AS name
      }
      RETURN name AS name
      """
    Then the result should be, in any order:
      | name    |
      | 'Carol' |
      | 'Erin'  |

  # gql-compat @ 9de1991, corpus/suite/24-optional-procedure.yaml, case optional/gp13/graph-variable-from-a-subquery (ISO subclauses 10.1, 20.6)
  @GP01 @GP11 @GP13 @GP17 @clause-10.1 @clause-11.1 @clause-20.6
  Scenario: [optional/gp13/graph-variable-from-a-subquery] A graph variable may be initialized from a nested query answering a graph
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
      CALL {
        PROPERTY GRAPH g = VALUE { RETURN CURRENT_PROPERTY_GRAPH }
        USE g
        MATCH (p:Person)
        RETURN COUNT(*) AS n
      }
      RETURN n AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/24-optional-procedure.yaml, case optional/gp16/at-schema-clause (ISO subclauses 9.2, 16.1)
  @GP01 @GP16 @clause-9.2 @clause-16.1 @clause-17.1
  Scenario: [optional/gp16/at-schema-clause] A procedure body may name the schema it resolves names against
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
      CALL {
        AT CURRENT_SCHEMA
        MATCH (p:Person)
        RETURN COUNT(*) AS n
      }
      RETURN n AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/24-optional-procedure.yaml, case optional/gp18/catalog-and-data-statement-mixing (ISO subclauses 9.2, 12.1)
  @GP01 @GP18 @GC04 @clause-9.2 @clause-12.1
  Scenario: [optional/gp18/catalog-and-data-statement-mixing] One procedure body may hold both a catalog statement and a data statement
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
      CALL {
        CREATE PROPERTY GRAPH gqlcompat_mixed ANY
        NEXT
        MATCH (p:Person)
        RETURN COUNT(*) AS n
      }
      RETURN n AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/24-optional-procedure.yaml, case optional/gp01/optional-call (ISO subclauses 15.1)
  @GP01 @GP03 @clause-15.1
  Scenario: [optional/gp01/optional-call] OPTIONAL CALL keeps the row when the body yields nothing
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
      OPTIONAL CALL (p) { MATCH (p)-[:WORKS_AT]->(c:Company) RETURN c.name AS company }
      RETURN p.name AS name, company AS company
      """
    Then the result should be, in any order:
      | name    | company  |
      | 'Alice' | 'Acme'   |
      | 'Bob'   | 'Acme'   |
      | 'Carol' | 'Globex' |
      | 'Dave'  | null     |
      | 'Erin'  | null     |

  # gql-compat @ 9de1991, corpus/suite/24-optional-procedure.yaml, case optional/gp01/call-a-body-that-writes (ISO subclauses 13.6, 15.1, 4.10.2.4)
  @GP01 @GD01 @clause-13.6 @clause-15.1
  Scenario: [optional/gp01/call-a-body-that-writes] A call whose body writes is a data-modifying statement and not a query
    Given an empty graph
    When executing query:
      """
      CALL { INSERT (:Note {t: 'x'}) }
      MATCH (n:Note)
      RETURN n.t AS t
      """
    Then the result should be, in order:
      | t   |
      | 'x' |

  # gql-compat @ 9de1991, corpus/suite/24-optional-procedure.yaml, case optional/gp01/call-a-body-that-changes-the-catalog (ISO subclauses 12.8, 15.1)
  @GP01 @GC04 @GP18 @clause-12.8 @clause-15.1
  Scenario: [optional/gp01/call-a-body-that-changes-the-catalog] A call whose body changes the catalog is a catalog-modifying statement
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
      CALL { CREATE GRAPH gqlcompat_call_catalog ANY }
      """
    Then the statement succeeds
