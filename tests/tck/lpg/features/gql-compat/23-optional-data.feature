# Translated from gql-compat @ 9de1991 (https://github.com/tamnd/gql-compat),
# corpus/suite/23-optional-data.yaml, licensed Apache-2.0 (LICENSE-gql-compat in this
# directory; gql-compat states no copyright notice and has no NOTICE file).
# Changed: the cases are rewritten as scenarios of lpg's conformance runner,
# with their fixtures as INSERT statements, by
# docs/evidence/lab-sprint-3/gqlcompat_translate.py. Do not edit by hand.

Feature: gql-compat 23-optional-data

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gd01/insert-node (ISO subclauses 13.2)
  @GD01 @clause-13.2 @clause-16.5
  Scenario: [optional/gd01/insert-node] INSERT adds a node and the same statement can return its properties
    Given an empty graph
    When executing query:
      """
      INSERT (x:Person {name: 'Zoe', age: 30})
      RETURN x.name AS name, x.age AS age
      """
    Then the result should be, in order:
      | name  | age |
      | 'Zoe' | 30  |

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gd01/the-shape-of-a-writing-program (ISO subclauses 9, 9.1, 13, 13.1)
  @GD01 @clause-9.1 @clause-13.1
  Scenario: [optional/gd01/the-shape-of-a-writing-program] A program that writes takes a different path through the standard than one that only reads, and every rule on it has a name
    Given an empty graph
    When executing query:
      """
      INSERT (x:Person {name: 'Zoe'})
      RETURN x.name AS name
      """
    Then the result should be, in order:
      | name  |
      | 'Zoe' |

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gd01/use-before-an-insert (ISO subclauses 13.1, 16.2)
  @GD01 @GQ01 @clause-13.1 @clause-16.2
  Scenario: [optional/gd01/use-before-an-insert] A use graph clause may focus a statement that writes
    Given an empty graph
    When executing query:
      """
      USE CURRENT_PROPERTY_GRAPH
      INSERT (x:Person {name: 'Zoe'})
      RETURN x.name AS name
      """
    Then the result should be, in order:
      | name  |
      | 'Zoe' |

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gd01/insert-in-braces (ISO subclauses 9.1, 13.1)
  @GD01 @clause-9.1 @clause-13.1
  Scenario: [optional/gd01/insert-in-braces] A statement that writes may be written inside braces on its own
    Given an empty graph
    When executing query:
      """
      { INSERT (:Person {name: 'Zoe'}) }
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gd01/use-before-a-braced-insert (ISO subclauses 13.1, 16.2)
  @GD01 @GQ01 @clause-13.1 @clause-16.2
  Scenario: [optional/gd01/use-before-a-braced-insert] A use graph clause may focus a braced statement that writes
    Given an empty graph
    When executing query:
      """
      USE CURRENT_PROPERTY_GRAPH { INSERT (:Person {name: 'Zoe'}) }
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gd01/insert-is-visible-to-a-later-match (ISO subclauses 13.2, 14.4)
  @GD01 @clause-13.2 @clause-14.4
  Scenario: [optional/gd01/insert-is-visible-to-a-later-match] A node inserted by one statement is matched by the next
    Given an empty graph
    And having executed:
      """
      INSERT (:Person {name: 'Zoe'})
      """
    When executing query:
      """
      MATCH (p:Person)
      RETURN p.name AS name
      """
    Then the result should be, in any order:
      | name  |
      | 'Zoe' |

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gd01/insert-edge-between-matched-nodes (ISO subclauses 13.1, 13.2)
  @GD01 @clause-13.1 @clause-13.2
  Scenario: [optional/gd01/insert-edge-between-matched-nodes] INSERT joins two nodes a MATCH bound in the same statement
    Given an empty graph
    And having executed:
      """
      INSERT (w1:Person {name: 'Ada', age: 36}),
             (w2:Person {name: 'Linus', age: 54})
      """
    When executing query:
      """
      MATCH (a:Person {name: 'Ada'}), (b:Person {name: 'Linus'})
      INSERT (a)-[k:KNOWS {since: 2020}]->(b)
      RETURN k.since AS since
      """
    Then the result should be, in order:
      | since |
      | 2020  |

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gd01/insert-two-path-patterns (ISO subclauses 13.2, 16.5)
  @GD01 @clause-13.2 @clause-16.5
  Scenario: [optional/gd01/insert-two-path-patterns] One INSERT writes two path patterns separated by a comma
    Given an empty graph
    When executing query:
      """
      INSERT (a:Person {name: 'Zoe'}), (b:Person {name: 'Yan'})
      RETURN a.name AS one, b.name AS two
      """
    Then the result should be, in order:
      | one   | two   |
      | 'Zoe' | 'Yan' |

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gd01/insert-edge-pointing-left (ISO subclauses 13.2)
  @GD01 @clause-13.2
  Scenario: [optional/gd01/insert-edge-pointing-left] INSERT writes an edge with the arrowhead on the left
    Given an empty graph
    And having executed:
      """
      INSERT (w1:Person {name: 'Ada', age: 36}),
             (w2:Person {name: 'Linus', age: 54})
      """
    And having executed:
      """
      MATCH (a:Person {name: 'Ada'}), (b:Person {name: 'Linus'}) INSERT (a)<-[:KNOWS {since: 2021}]-(b)
      """
    When executing query:
      """
      MATCH (x:Person)-[:KNOWS]->(y:Person)
      RETURN x.name AS tail, y.name AS head
      """
    Then the result should be, in order:
      | tail    | head  |
      | 'Linus' | 'Ada' |

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gd01/insert-undirected-edge (ISO subclauses 13.2)
  @GD01 @GH02 @clause-13.2
  Scenario: [optional/gd01/insert-undirected-edge] INSERT writes an edge with no direction at all
    Given an empty graph
    And having executed:
      """
      INSERT (w1:Person {name: 'Ada', age: 36}),
             (w2:Person {name: 'Linus', age: 54})
      """
    And having executed:
      """
      MATCH (a:Person {name: 'Ada'}), (b:Person {name: 'Linus'}) INSERT (a)~[:KNOWS {since: 2022}]~(b)
      """
    When executing query:
      """
      MATCH (x:Person)~[:KNOWS]~(y:Person)
      WHERE x.name = 'Ada'
      RETURN y.name AS name
      """
    Then the result should be, in any order:
      | name    |
      | 'Linus' |

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gd01/set-property (ISO subclauses 13.3, 22.10, 4.17.1, 4.17.2, 4.17.3)
  @GD01 @clause-13.3
  Scenario: [optional/gd01/set-property] SET assigns a property on a bound element
    Given an empty graph
    And having executed:
      """
      INSERT (w1:Person {name: 'Ada', age: 36}),
             (w2:Person {name: 'Linus', age: 54})
      """
    When executing query:
      """
      MATCH (p:Person {name: 'Ada'})
      SET p.age = 37
      RETURN p.age AS age
      """
    Then the result should be, in order:
      | age |
      | 37  |

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gd01/set-all-properties (ISO subclauses 13.3)
  @GD01 @clause-13.3
  Scenario: [optional/gd01/set-all-properties] Assigning a whole record replaces every property the element had
    Given an empty graph
    And having executed:
      """
      INSERT (w1:Person {name: 'Ada', age: 36}),
             (w2:Person {name: 'Linus', age: 54})
      """
    When executing query:
      """
      MATCH (p:Person {name: 'Ada'})
      SET p = {name: 'Ada Lovelace'}
      RETURN p.name AS name, p.age AS age
      """
    Then the result should be, in order:
      | name           | age  |
      | 'Ada Lovelace' | null |

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gd01/remove-property (ISO subclauses 13.4)
  @GD01 @clause-13.4
  Scenario: [optional/gd01/remove-property] REMOVE takes a property off an element, leaving a read of it null
    Given an empty graph
    And having executed:
      """
      INSERT (w1:Person {name: 'Ada', age: 36}),
             (w2:Person {name: 'Linus', age: 54})
      """
    When executing query:
      """
      MATCH (p:Person {name: 'Ada'})
      REMOVE p.age
      RETURN p.age AS age
      """
    Then the result should be, in order:
      | age  |
      | null |

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gd02/set-label (ISO subclauses 13.3)
  @GD01 @GD02 @clause-13.3
  Scenario: [optional/gd02/set-label] SET adds a label to an element
    Given an empty graph
    And having executed:
      """
      INSERT (w1:Person {name: 'Ada', age: 36}),
             (w2:Person {name: 'Linus', age: 54})
      """
    And having executed:
      """
      MATCH (p:Person {name: 'Ada'}) SET p:Employee
      """
    When executing query:
      """
      MATCH (x:Employee)
      RETURN x.name AS name
      """
    Then the result should be, in any order:
      | name  |
      | 'Ada' |

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gd02/remove-label (ISO subclauses 13.4)
  @GD01 @GD02 @clause-13.4
  Scenario: [optional/gd02/remove-label] REMOVE takes a label off an element, and the element stops matching it
    Given an empty graph
    And having executed:
      """
      INSERT (m1:Person&Employee {name: 'Mika'}),
             (m2:Person {name: 'Noor'})
      """
    And having executed:
      """
      MATCH (x:Employee) REMOVE x:Employee
      """
    When executing query:
      """
      MATCH (x:Employee)
      RETURN x.name AS name
      """
    Then the result should be, in any order:
      | name |

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gd04/delete-node (ISO subclauses 13.5)
  @GD01 @GD04 @clause-13.5
  Scenario: [optional/gd04/delete-node] DELETE removes a node named by a simple expression
    Given an empty graph
    And having executed:
      """
      INSERT (w1:Person {name: 'Ada', age: 36}),
             (w2:Person {name: 'Linus', age: 54})
      """
    And having executed:
      """
      MATCH (p:Person {name: 'Ada'}) DELETE p
      """
    When executing query:
      """
      MATCH (p:Person)
      RETURN p.name AS name
      """
    Then the result should be, in any order:
      | name    |
      | 'Linus' |

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gd03/delete-item-is-a-subquery (ISO subclauses 13.5, 20.9)
  @GD01 @GD03 @clause-13.5 @clause-20.6 @clause-20.9
  Scenario: [optional/gd03/delete-item-is-a-subquery] DELETE removes the element a nested query answers
    Given an empty graph
    And having executed:
      """
      INSERT (w1:Person {name: 'Ada', age: 36}),
             (w2:Person {name: 'Linus', age: 54})
      """
    And having executed:
      """
      DELETE VALUE { MATCH (p:Person) WHERE p.name = 'Ada' RETURN p }
      """
    When executing query:
      """
      MATCH (p:Person)
      RETURN p.name AS name
      """
    Then the result should be, in any order:
      | name    |
      | 'Linus' |

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gd04/detach-delete-node (ISO subclauses 13.5)
  @GD01 @GD04 @clause-13.5
  Scenario: [optional/gd04/detach-delete-node] DETACH DELETE removes a node together with the edges on it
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
    And having executed:
      """
      MATCH (p:Person {name: 'Carol'}) DETACH DELETE p
      """
    When executing query:
      """
      MATCH ()-[k:KNOWS]->()
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 2 |

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gd01/delete-edge (ISO subclauses 13.5)
  @GD01 @GD04 @clause-13.5
  Scenario: [optional/gd01/delete-edge] Deleting an edge leaves both of its endpoints in place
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
    And having executed:
      """
      MATCH (:Person {name: 'Alice'})-[k:KNOWS]->(:Person {name: 'Bob'}) DELETE k
      """
    When executing query:
      """
      MATCH (p:Person)
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gc04/create-graph (ISO subclauses 12.4, 4.3.1, 4.3.5.1, 4.3.5.2)
  @GC04 @GG01 @clause-12.1 @clause-12.4 @clause-17.2
  Scenario: [optional/gc04/create-graph] CREATE GRAPH adds a graph with an open graph type to the catalog
    Given an empty graph
    When executing query:
      """
      CREATE GRAPH gqlcompat_create ANY
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gc04/create-property-graph-keyword (ISO subclauses 12.4)
  @GC04 @GG01 @clause-12.4 @clause-17.2
  Scenario: [optional/gc04/create-property-graph-keyword] The PROPERTY keyword is optional and both spellings must be accepted
    Given an empty graph
    When executing query:
      """
      CREATE PROPERTY GRAPH gqlcompat_create_property ANY
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gc05/create-graph-if-not-exists (ISO subclauses 12.4)
  @GC04 @GC05 @clause-12.4
  Scenario: [optional/gc05/create-graph-if-not-exists] IF NOT EXISTS makes a second CREATE GRAPH of the same name succeed
    Given an empty graph
    And having executed:
      """
      CREATE GRAPH gqlcompat_ifne ANY
      """
    When executing query:
      """
      CREATE GRAPH IF NOT EXISTS gqlcompat_ifne ANY
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gc04/drop-graph (ISO subclauses 12.5)
  @GC04 @clause-12.5 @clause-12.7
  Scenario: [optional/gc04/drop-graph] DROP GRAPH removes a graph from the catalog
    Given an empty graph
    And having executed:
      """
      CREATE GRAPH gqlcompat_drop ANY
      """
    When executing query:
      """
      DROP GRAPH gqlcompat_drop
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gc01/create-schema (ISO subclauses 12.2, 4.2.5.1, 4.2.5.3)
  @GC01 @clause-12.2
  Scenario: [optional/gc01/create-schema] CREATE SCHEMA adds a schema at an absolute directory path
    Given an empty graph
    When executing query:
      """
      CREATE SCHEMA /gqlcompat_schema
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gc01/create-schema-under-another-schema (ISO subclauses 12.2, 17.1, 22.9, 4.2.5.2)
  @GC01 @clause-12.2 @clause-17.1
  Scenario: [optional/gc01/create-schema-under-another-schema] A schema may be created at a path with a directory in it
    Given an empty graph
    And having executed:
      """
      CREATE SCHEMA /gqlcompat_parent
      """
    When executing query:
      """
      CREATE SCHEMA /gqlcompat_parent/gqlcompat_child
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gc02/create-schema-if-not-exists (ISO subclauses 12.2)
  @GC01 @GC02 @clause-12.2
  Scenario: [optional/gc02/create-schema-if-not-exists] IF NOT EXISTS makes a second CREATE SCHEMA of the same name succeed
    Given an empty graph
    And having executed:
      """
      CREATE SCHEMA /gqlcompat_schema_ifne
      """
    When executing query:
      """
      CREATE SCHEMA IF NOT EXISTS /gqlcompat_schema_ifne
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gc01/drop-schema (ISO subclauses 12.3)
  @GC01 @clause-12.3
  Scenario: [optional/gc01/drop-schema] DROP SCHEMA removes a schema from the catalog
    Given an empty graph
    And having executed:
      """
      CREATE SCHEMA /gqlcompat_schema_drop
      """
    When executing query:
      """
      DROP SCHEMA /gqlcompat_schema_drop
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gg03/graph-type-inline (ISO subclauses 12.4, 18.2)
  @GC04 @GG02 @GG03 @clause-12.4 @clause-18.1 @clause-18.2 @clause-18.5
  Scenario: [optional/gg03/graph-type-inline] A graph can be created with its type written inline
    Given an empty graph
    When executing query:
      """
      CREATE PROPERTY GRAPH gqlcompat_typed { (:Person {name :: STRING}) }
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gc04/create-graph-in-a-named-schema (ISO subclauses 12.4, 17.1, 17.6)
  @GC01 @GC04 @GG01 @clause-12.4 @clause-17.1 @clause-17.2 @clause-17.6
  Scenario: [optional/gc04/create-graph-in-a-named-schema] A graph may be created inside a schema rather than beside the session's own
    Given an empty graph
    And having executed:
      """
      CREATE SCHEMA /gqlcompat_graph_home
      """
    When executing query:
      """
      CREATE PROPERTY GRAPH /gqlcompat_graph_home/gqlcompat_nested ANY
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gc04/create-graph-with-a-delimited-name (ISO subclauses 12.4, 17.2, 21.3)
  @GC04 @GG01 @clause-12.4 @clause-17.2 @clause-21.3
  Scenario: [optional/gc04/create-graph-with-a-delimited-name] A graph name may be written in backticks and hold a space
    Given an empty graph
    When executing query:
      """
      CREATE PROPERTY GRAPH `gqlcompat delimited` ANY
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gg03/graph-typed-by-a-reference (ISO subclauses 12.4, 12.6, 17.3, 4.3.3)
  @GC01 @GC04 @GG02 @GG03 @clause-12.4 @clause-12.6 @clause-17.3
  Scenario: [optional/gg03/graph-typed-by-a-reference] A graph may take its type from a graph type already in the catalog
    Given an empty graph
    And having executed:
      """
      CREATE PROPERTY GRAPH TYPE gqlcompat_named_type { (:Person {name :: STRING}) }
      """
    When executing query:
      """
      CREATE PROPERTY GRAPH gqlcompat_by_reference :: gqlcompat_named_type
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gg03/graph-type-copied-from-another (ISO subclauses 12.6)
  @GC01 @GG03 @clause-12.6 @clause-17.3
  Scenario: [optional/gg03/graph-type-copied-from-another] A graph type may be created as a copy of a graph type
    Given an empty graph
    And having executed:
      """
      CREATE PROPERTY GRAPH TYPE gqlcompat_copy_type_src { (:Person) }
      """
    When executing query:
      """
      CREATE PROPERTY GRAPH TYPE gqlcompat_copy_type COPY OF gqlcompat_copy_type_src
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gc03/create-graph-type-if-not-exists (ISO subclauses 12.6)
  @GC01 @GC03 @GG03 @clause-12.6 @clause-17.3
  Scenario: [optional/gc03/create-graph-type-if-not-exists] A graph type is a catalog object in its own right
    Given an empty graph
    And having executed:
      """
      CREATE PROPERTY GRAPH TYPE gqlcompat_gt { (:Person) }
      """
    When executing query:
      """
      CREATE PROPERTY GRAPH TYPE IF NOT EXISTS gqlcompat_gt { (:Person) }
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gg04/graph-type-like-a-graph (ISO subclauses 12.4)
  @GC04 @GG04 @clause-12.4
  Scenario: [optional/gg04/graph-type-like-a-graph] LIKE takes the type of an existing graph
    Given an empty graph
    And having executed:
      """
      CREATE PROPERTY GRAPH gqlcompat_like_src { (:Person) }
      """
    When executing query:
      """
      CREATE PROPERTY GRAPH gqlcompat_like LIKE gqlcompat_like_src
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gg05/graph-as-copy-of (ISO subclauses 12.4)
  @GC04 @GG05 @clause-12.4
  Scenario: [optional/gg05/graph-as-copy-of] A graph source copies the contents of another graph
    Given an empty graph
    And having executed:
      """
      CREATE PROPERTY GRAPH gqlcompat_copy_src ANY
      """
    When executing query:
      """
      CREATE PROPERTY GRAPH gqlcompat_copy ANY AS COPY OF gqlcompat_copy_src
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gg05/graph-as-copy-of-holds-the-rows (ISO subclauses 12.4, 16.2)
  @GC04 @GG05 @GQ01 @clause-12.4 @clause-16.2
  Scenario: [optional/gg05/graph-as-copy-of-holds-the-rows] A copy of a graph that holds data holds the same data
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
    And having executed:
      """
      CREATE PROPERTY GRAPH gqlcompat_copy_rows ANY AS COPY OF CURRENT_PROPERTY_GRAPH
      """
    When executing query:
      """
      USE gqlcompat_copy_rows
      MATCH (p:Person)
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gt01/start-transaction-and-commit (ISO subclauses 8.1, 8.4, 4.6.1, 4.6.2)
  @GT01 @clause-8.1 @clause-8.4
  Scenario: [optional/gt01/start-transaction-and-commit] An explicit transaction can be opened and committed
    Given an empty graph
    And having executed:
      """
      START TRANSACTION
      """
    When executing query:
      """
      COMMIT
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gt01/rollback-undoes-an-insert (ISO subclauses 8.1, 8.3)
  @GT01 @GD01 @clause-8.1 @clause-8.3
  Scenario: [optional/gt01/rollback-undoes-an-insert] ROLLBACK discards what the transaction wrote
    Given an empty graph
    And having executed:
      """
      START TRANSACTION
      """
    And having executed:
      """
      INSERT (:Person {name: 'Zoe'})
      """
    And having executed:
      """
      ROLLBACK
      """
    When executing query:
      """
      MATCH (p:Person)
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 0 |

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gt02/read-only-transaction (ISO subclauses 8.1, 8.2, 4.6.3)
  @GT01 @GT02 @clause-8.1 @clause-8.2
  Scenario: [optional/gt02/read-only-transaction] A transaction can be opened with a declared access mode
    Given an empty graph
    And having executed:
      """
      START TRANSACTION READ ONLY
      """
    When executing query:
      """
      ROLLBACK
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gt03/two-graphs-written-in-one-transaction (ISO subclauses 8.1, 16.2)
  @GT03 @clause-8.1 @clause-8.4 @clause-11.1 @clause-16.2
  Scenario: [optional/gt03/two-graphs-written-in-one-transaction] One transaction can write into two graphs and both writes survive the commit
    Given an empty graph
    And having executed:
      """
      CREATE PROPERTY GRAPH gqlcompat_gt03_a ANY
      """
    And having executed:
      """
      CREATE PROPERTY GRAPH gqlcompat_gt03_b ANY
      """
    And having executed:
      """
      START TRANSACTION
      """
    And having executed:
      """
      USE gqlcompat_gt03_a INSERT (:Person {name: 'Ana'})
      """
    And having executed:
      """
      USE gqlcompat_gt03_b INSERT (:Person {name: 'Bo'})
      """
    And having executed:
      """
      COMMIT
      """
    When executing query:
      """
      USE gqlcompat_gt03_b
      MATCH (p:Person)
      RETURN p.name AS name
      """
    Then the result should be, in order:
      | name |
      | 'Bo' |

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gs03/session-set-value-parameter (ISO subclauses 7.1, 7.4)
  @GS03 @clause-7.1 @clause-7.4
  Scenario: [optional/gs03/session-set-value-parameter] SESSION SET VALUE defines a parameter the session can then read
    Given an empty graph
    And having executed:
      """
      SESSION SET VALUE $threshold = 40
      """
    When executing query:
      """
      RETURN $threshold AS v
      """
    Then the result should be, in order:
      | v  |
      | 40 |

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gs14/session-set-value-from-expression (ISO subclauses 7.1)
  @GS03 @GS14 @clause-7.1
  Scenario: [optional/gs14/session-set-value-from-expression] A session value parameter can be initialized from an expression
    Given an empty graph
    And having executed:
      """
      SESSION SET VALUE $doubled = 20 * 2
      """
    When executing query:
      """
      RETURN $doubled AS v
      """
    Then the result should be, in order:
      | v  |
      | 40 |

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gs08/session-reset-parameters (ISO subclauses 7.2)
  @GS03 @GS08 @clause-7.2
  Scenario: [optional/gs08/session-reset-parameters] SESSION RESET PARAMETERS clears what SESSION SET defined
    Given an empty graph
    And having executed:
      """
      SESSION SET VALUE $gone = 1
      """
    When executing query:
      """
      SESSION RESET ALL PARAMETERS
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gs06/session-reset-graph (ISO subclauses 7.2)
  @GS06 @clause-7.2
  Scenario: [optional/gs06/session-reset-graph] SESSION RESET PROPERTY GRAPH restores the default working graph
    Given an empty graph
    When executing query:
      """
      SESSION RESET PROPERTY GRAPH
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gs01/session-set-graph-parameter (ISO subclauses 7.1, 11.1, 4.5.2.3)
  @GS01 @GS12 @clause-7.1 @clause-11.1
  Scenario: [optional/gs01/session-set-graph-parameter] SESSION SET PROPERTY GRAPH names a graph the session can then use
    Given an empty graph
    And having executed:
      """
      SESSION SET PROPERTY GRAPH $working = CURRENT_PROPERTY_GRAPH
      """
    When executing query:
      """
      USE $working MATCH (n) RETURN COUNT(*) AS n
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gs15/session-set-time-zone (ISO subclauses 7.1, 4.5.2.3)
  @GS15 @clause-7.1
  Scenario: [optional/gs15/session-set-time-zone] SESSION SET TIME ZONE moves the session's zone displacement
    Given an empty graph
    When executing query:
      """
      SESSION SET TIME ZONE '+00:00'
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gs07/session-reset-time-zone (ISO subclauses 7.2, 4.5.2.3)
  @GS07 @GS15 @clause-7.2
  Scenario: [optional/gs07/session-reset-time-zone] SESSION RESET TIME ZONE puts the zone displacement back
    Given an empty graph
    And having executed:
      """
      SESSION SET TIME ZONE '+00:00'
      """
    When executing query:
      """
      SESSION RESET TIME ZONE
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gs05/session-reset-schema (ISO subclauses 7.2, 4.5.2.3)
  @GS05 @clause-7.2
  Scenario: [optional/gs05/session-reset-schema] SESSION RESET SCHEMA puts the session schema back
    Given an empty graph
    When executing query:
      """
      SESSION RESET SCHEMA
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gs16/session-reset-one-parameter (ISO subclauses 7.2, 4.5.2.3)
  @GS03 @GS16 @clause-7.2 @clause-7.4
  Scenario: [optional/gs16/session-reset-one-parameter] SESSION RESET PARAMETER clears one parameter and leaves the rest
    Given an empty graph
    And having executed:
      """
      SESSION SET VALUE $dropped = 1
      """
    And having executed:
      """
      SESSION SET VALUE $kept = 2
      """
    And having executed:
      """
      SESSION RESET PARAMETER $dropped
      """
    When executing query:
      """
      RETURN $kept AS v
      """
    Then the result should be, in order:
      | v |
      | 2 |

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gs11/session-set-value-from-a-subquery (ISO subclauses 7.1)
  @GS03 @GS11 @clause-7.1
  Scenario: [optional/gs11/session-set-value-from-a-subquery] A session value parameter can be initialized from a subquery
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
    And having executed:
      """
      SESSION SET VALUE $people = { MATCH (p:Person) RETURN COUNT(*) AS n }
      """
    When executing query:
      """
      RETURN $$people AS v
      """
    Then the result should be, in order:
      | v |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gs02/session-set-binding-table-from-a-subquery (ISO subclauses 7.1, 14.8)
  @GS02 @GS10 @clause-7.1 @clause-14.8
  Scenario: [optional/gs02/session-set-binding-table-from-a-subquery] SESSION SET BINDING TABLE holds the rows a subquery answered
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
    And having executed:
      """
      SESSION SET BINDING TABLE $berliners = { MATCH (p:Person) WHERE p.city = 'Berlin' RETURN p.name AS name }
      """
    When executing query:
      """
      FOR r IN $$berliners
      RETURN r.name AS name
      """
    Then the result should be, in any order:
      | name    |
      | 'Alice' |
      | 'Carol' |

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gs13/session-set-binding-table-from-a-reference (ISO subclauses 7.1, 11.2, 14.8)
  @GS02 @GS13 @clause-7.1 @clause-11.2 @clause-14.8 @clause-17.7
  Scenario: [optional/gs13/session-set-binding-table-from-a-reference] A session binding table parameter can be initialized from another one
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
    And having executed:
      """
      SESSION SET BINDING TABLE $first = { MATCH (p:Person) WHERE p.age = 27 RETURN p.name AS name }
      """
    And having executed:
      """
      SESSION SET BINDING TABLE $second = $first
      """
    When executing query:
      """
      FOR r IN $$second
      RETURN r.name AS name
      """
    Then the result should be, in any order:
      | name   |
      | 'Bob'  |
      | 'Dave' |

  # gql-compat @ 9de1991, corpus/suite/23-optional-data.yaml, case optional/gs04/session-reset-all-characteristics (ISO subclauses 7.2, 4.5.2.2, 4.5.2.3)
  @GS04 @clause-7.2
  Scenario: [optional/gs04/session-reset-all-characteristics] SESSION RESET ALL CHARACTERISTICS returns the session to how it started
    Given an empty graph
    When executing query:
      """
      SESSION RESET ALL CHARACTERISTICS
      """
    Then the statement succeeds
