# lpg's own scenarios (MIT, lpg project) for the approved optional features
# that no selected opengql/tck, openCypher TCK or gql-compat scenario
# exercises: GV40, GQ01, GT01 (commit and rollback), GP18, GT03, and the
# positive forms of GD01 and GG02 (rmp #52; FR-GQL-002). From [15] on: forms
# that the first run of the complete corpus showed no scenario covers (rmp
# #543).

Feature: Approved optional features without TCK coverage

  @GV40
  Scenario: [1] A zoned datetime keeps its offset
    Given any graph
    When executing query:
      """
      RETURN ZONED_DATETIME('2015-07-21T21:40:32.142+01:00') AS z
      """
    Then the result should be, in order:
      | z                               |
      | '2015-07-21T21:40:32.142+01:00' |
    And no side effects

  @GV40
  Scenario: [2] A zoned time keeps its offset
    Given any graph
    When executing query:
      """
      RETURN ZONED_TIME('21:40:32+01:00') AS t
      """
    Then the result should be, in order:
      | t                |
      | '21:40:32+01:00' |
    And no side effects

  @GQ01 @GC04
  Scenario: [3] USE runs a statement on another graph
    Given an empty graph
    And having executed:
      """
      CREATE GRAPH /public/other ANY
      """
    And having executed:
      """
      USE /public/other INSERT (:A {x: 1})
      """
    When executing query:
      """
      USE /public/other MATCH (n:A) RETURN n.x AS x
      """
    Then the result should be, in order:
      | x |
      | 1 |
    And no side effects

  @GQ01 @GC04
  Scenario: [4] A write through USE leaves the session graph unchanged
    Given an empty graph
    And having executed:
      """
      CREATE GRAPH /public/other ANY
      """
    And having executed:
      """
      USE /public/other INSERT (:A {x: 1})
      """
    When executing query:
      """
      MATCH (n:A) RETURN COUNT(*) AS c
      """
    Then the result should be, in order:
      | c |
      | 0 |
    And no side effects

  @GT01 @GD01
  Scenario: [5] COMMIT makes an explicit transaction's write visible
    Given an empty graph
    And having executed:
      """
      START TRANSACTION
      """
    And having executed:
      """
      INSERT (:T {v: 1})
      """
    And having executed:
      """
      COMMIT
      """
    When executing query:
      """
      MATCH (n:T) RETURN n.v AS v
      """
    Then the result should be, in order:
      | v |
      | 1 |
    And no side effects

  @GT01 @GD01
  Scenario: [6] ROLLBACK discards an explicit transaction's write
    Given an empty graph
    And having executed:
      """
      START TRANSACTION
      """
    And having executed:
      """
      INSERT (:T {v: 1})
      """
    And having executed:
      """
      ROLLBACK
      """
    When executing query:
      """
      MATCH (n:T) RETURN COUNT(*) AS c
      """
    Then the result should be, in order:
      | c |
      | 0 |
    And no side effects

  @GP18 @GT01 @GC04 @GQ01
  Scenario: [7] A transaction creates a graph and then writes to it
    Given an empty graph
    And having executed:
      """
      START TRANSACTION
      """
    And having executed:
      """
      CREATE GRAPH /public/fresh ANY
      """
    And having executed:
      """
      USE /public/fresh INSERT (:B)
      """
    And having executed:
      """
      COMMIT
      """
    When executing query:
      """
      USE /public/fresh MATCH (n:B) RETURN COUNT(*) AS c
      """
    Then the result should be, in order:
      | c |
      | 1 |
    And no side effects

  @GT03 @GT01 @GQ01 @GC04
  Scenario: [8] One transaction writes to two graphs
    Given an empty graph
    And having executed:
      """
      CREATE GRAPH /public/g2 ANY
      """
    And having executed:
      """
      START TRANSACTION
      """
    And having executed:
      """
      INSERT (:C {g: 'default'})
      """
    And having executed:
      """
      USE /public/g2 INSERT (:C {g: 'second'})
      """
    And having executed:
      """
      COMMIT
      """
    When executing query:
      """
      USE /public/g2 MATCH (n:C) RETURN n.g AS g
      """
    Then the result should be, in order:
      | g        |
      | 'second' |
    And no side effects

  @GT03 @GT01 @GQ01 @GC04
  Scenario: [9] A rolled-back transaction leaves both graphs unchanged
    Given an empty graph
    And having executed:
      """
      CREATE GRAPH /public/g2 ANY
      """
    And having executed:
      """
      START TRANSACTION
      """
    And having executed:
      """
      INSERT (:C {g: 'default'})
      """
    And having executed:
      """
      USE /public/g2 INSERT (:C {g: 'second'})
      """
    And having executed:
      """
      ROLLBACK
      """
    When executing query:
      """
      MATCH (n:C) RETURN COUNT(*) AS c
      """
    Then the result should be, in order:
      | c |
      | 0 |
    And no side effects

  @GD01
  Scenario: [10] INSERT creates nodes, an edge and their properties
    Given an empty graph
    When executing query:
      """
      INSERT (a:P {name: 'a'})-[:R {w: 2}]->(b:P {name: 'b'})
      """
    Then the result should be empty
    And the side effects should be:
      | +nodes         | 2 |
      | +relationships | 1 |
      | +properties    | 3 |
      | +labels        | 1 |

  @GD01
  Scenario: [11] SET and REMOVE change the properties of a node
    Given an empty graph
    And having executed:
      """
      INSERT (:P {name: 'a', v: 1})
      """
    When executing query:
      """
      MATCH (n:P) SET n.v = 2 REMOVE n.name RETURN n.v AS v, n.name AS name
      """
    Then the result should be, in order:
      | v | name |
      | 2 | null |
    # A changed value is one removal and one addition (openCypher TCK,
    # README.adoc "Side effects of executing a query").
    And the side effects should be:
      | +properties | 1 |
      | -properties | 2 |
    # Neo4j 2026.09.0 reports 2 properties set: one set, one removed.
    And the summary should be:
      | properties_set | 2 |

  @GD01
  Scenario: [12] A returned node has its labels and properties
    Given an empty graph
    And having executed:
      """
      INSERT (:P&Q {name: 'a'})
      """
    When executing query:
      """
      MATCH (n:P) RETURN n
      """
    Then the result should be, in order:
      | n                    |
      | (:P:Q {name: 'a'})   |
    And no side effects

  @GG02 @GG03 @GC04 @GQ01
  Scenario: [13] A write outside a closed graph type fails with a graph type violation
    Given an empty graph
    And having executed:
      """
      CREATE GRAPH /public/tg { (P :P {name STRING}) }
      """
    When executing query:
      """
      USE /public/tg INSERT (:Q)
      """
    Then an exception condition should be raised: G2000

  @GG02 @GG03 @GC04 @GQ01
  Scenario: [14] A write inside a closed graph type succeeds
    Given an empty graph
    And having executed:
      """
      CREATE GRAPH /public/tg { (P :P {name STRING}) }
      """
    And having executed:
      """
      USE /public/tg INSERT (:P {name: 'a'})
      """
    When executing query:
      """
      USE /public/tg MATCH (n:P) RETURN n.name AS name
      """
    Then the result should be, in order:
      | name |
      | 'a'  |
    And no side effects

  @G007 @G003
  Scenario: [15] KEEP applies its prefix to every pattern, which may match the same edges
    Given an empty graph
    And having executed:
      """
      INSERT (a:N {i: 0}), (b:N {i: 1}), (a)-[:R]->(b)
      """
    When executing query:
      """
      MATCH REPEATABLE ELEMENTS (a:N)-[:R]->+(b:N), (a)-[:R]->+(c:N) KEEP ANY SHORTEST
      RETURN a.i AS a, b.i AS b, c.i AS c
      """
    Then the result should be, in any order:
      | a | b | c |
      | 0 | 1 | 1 |
    And no side effects

  @GA09 @G003
  Scenario: [16] Two paths over the same edge are equal
    Given an empty graph
    And having executed:
      """
      INSERT (a:N {i: 0}), (b:N {i: 1}), (a)-[:R]->(b)
      """
    When executing query:
      """
      MATCH REPEATABLE ELEMENTS p = (a:N)-[:R]->(b:N), q = (c:N)-[:R]->(d:N)
      RETURN p = q AS alike
      """
    Then the result should be, in any order:
      | alike |
      | true |
    And no side effects

  @GP18 @GQ20
  Scenario: [17] A catalog-modifying statement and a query in one program
    Given an empty graph
    And having executed:
      """
      INSERT (:P)
      """
    When executing query:
      """
      CREATE GRAPH /public/g ANY
      NEXT
      MATCH (p:P) RETURN COUNT(*) AS n
      """
    Then the result should be, in any order:
      | n |
      | 1 |
    And the side effects should be:
      | +graphs | 1 |

  @GP18 @GP01
  Scenario: [18] The body of a CALL runs its catalog-modifying statement once per row
    Given an empty graph
    And having executed:
      """
      INSERT (:P), (:P), (:P)
      """
    When executing query:
      """
      MATCH (p:P)
      CALL { CREATE GRAPH IF NOT EXISTS /public/g ANY NEXT RETURN 1 AS one }
      RETURN SUM(one) AS n
      """
    Then the result should be, in any order:
      | n |
      | 3 |
    And the side effects should be:
      | +graphs | 1 |

  @GP18 @GP01
  Scenario: [19] A CALL whose body changes the catalog among catalog-modifying statements
    Given an empty graph
    When executing query:
      """
      CREATE SCHEMA /s
      CALL { CREATE GRAPH /s/g ANY }
      CREATE GRAPH /s/h LIKE /s/g
      """
    Then the result should be empty
    And the side effects should be:
      | +schemas | 1 |
      | +graphs | 2 |

  @GQ18
  Scenario: [20] A nested query may not change the catalog
    Given an empty graph
    When executing query:
      """
      RETURN VALUE { CALL { CREATE GRAPH /public/g ANY } RETURN 1 AS x } AS x
      """
    Then an exception condition should be raised: 42000

  @GP18
  Scenario: [21] A failure after a catalog-modifying statement undoes it
    Given an empty graph
    When executing query:
      """
      CREATE GRAPH /public/g ANY NEXT RETURN 1 / 0 AS x
      """
    Then an exception condition should be raised: 22012

  @GC05
  Scenario: [22] Dropping a graph of a schema that does not exist, if it exists
    Given an empty graph
    When executing query:
      """
      DROP GRAPH IF EXISTS /nowhere/g
      """
    Then the result should be empty
    And no side effects

  @GP18
  Scenario: [23] A program writes and reads the graph it creates
    Given an empty graph
    When executing query:
      """
      CREATE GRAPH /public/g ANY
      NEXT
      USE /public/g INSERT (:A {k: 1}), (:A {k: 2})
      NEXT
      USE /public/g MATCH (a:A) RETURN SUM(a.k) AS k
      """
    Then the result should be, in order:
      | k |
      | 3 |
    And the side effects should be:
      | +graphs     | 1 |
      | +labels     | 1 |
      | +nodes      | 2 |
      | +properties | 2 |

  @GP18
  Scenario: [24] A graph that the program dropped is not in the catalog
    Given an empty graph
    And having executed:
      """
      CREATE GRAPH /public/g ANY
      """
    When executing query:
      """
      DROP GRAPH /public/g
      NEXT
      USE /public/g MATCH (n) RETURN COUNT(*) AS n
      """
    Then an exception condition should be raised: 42002

  @GP18
  Scenario: [25] A catalog-modifying statement after NEXT runs once
    Given an empty graph
    And having executed:
      """
      INSERT (:P), (:P)
      """
    When executing query:
      """
      MATCH (p:P) RETURN p
      NEXT
      CREATE GRAPH /public/g ANY
      NEXT
      RETURN 1 AS one
      """
    Then the result should be, in order:
      | one |
      | 1 |
    And the side effects should be:
      | +graphs | 1 |
