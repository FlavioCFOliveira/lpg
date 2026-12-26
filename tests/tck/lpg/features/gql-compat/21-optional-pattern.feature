# Translated from gql-compat @ 9de1991 (https://github.com/tamnd/gql-compat),
# corpus/suite/21-optional-pattern.yaml, licensed Apache-2.0 (LICENSE-gql-compat in this
# directory; gql-compat states no copyright notice and has no NOTICE file).
# Changed: the cases are rewritten as scenarios of lpg's conformance runner,
# with their fixtures as INSERT statements, by
# docs/evidence/lab-sprint-3/gqlcompat_translate.py. Do not edit by hand.

Feature: gql-compat 21-optional-pattern

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g043/full-edge-pointing-left (ISO subclauses 16.7)
  @G043 @clause-16.7
  Scenario: [optional/g043/full-edge-pointing-left] A left-pointing full edge pattern traverses an edge against its direction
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
      MATCH (a:Step)<-[:LINK]-(b:Step)
      WHERE a.step = 1
      RETURN b.step AS step
      """
    Then the result should be, in any order:
      | step |
      | 0    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g043/full-edge-any-direction (ISO subclauses 16.7)
  @G043 @clause-16.7
  Scenario: [optional/g043/full-edge-any-direction] An any-direction full edge pattern traverses an edge either way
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
      MATCH (a:Step)-[:LINK]-(b:Step)
      WHERE a.step = 2
      RETURN b.step AS step
      """
    Then the result should be, in any order:
      | step |
      | 1    |
      | 3    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g044/abbreviated-edge-right (ISO subclauses 16.7)
  @G044 @clause-16.7
  Scenario: [optional/g044/abbreviated-edge-right] The arrow abbreviation stands for an edge pattern with no filler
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
      MATCH (a:Step)->(b:Step)
      WHERE a.step = 0
      RETURN b.step AS step
      """
    Then the result should be, in any order:
      | step |
      | 1    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g044/abbreviated-edge-left (ISO subclauses 16.7)
  @G044 @clause-16.7
  Scenario: [optional/g044/abbreviated-edge-left] The reversed arrow abbreviation traverses against the direction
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
      MATCH (a:Step)<-(b:Step)
      WHERE a.step = 1
      RETURN b.step AS step
      """
    Then the result should be, in any order:
      | step |
      | 0    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g045/abbreviated-edge-left-or-right (ISO subclauses 16.7)
  @G045 @clause-16.7
  Scenario: [optional/g045/abbreviated-edge-left-or-right] The double-headed abbreviation matches an edge in either direction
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
      MATCH (a:Step)<->(b:Step)
      WHERE a.step = 2
      RETURN b.step AS step
      """
    Then the result should be, in any order:
      | step |
      | 1    |
      | 3    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/gh02/undirected-edge-pattern (ISO subclauses 16.7)
  @GH02 @clause-16.7
  Scenario: [optional/gh02/undirected-edge-pattern] An undirected edge pattern matches an edge stored without a direction
    Given an empty graph
    And having executed:
      """
      INSERT (u1:Peer {name: 'north'}),
             (u2:Peer {name: 'south'}),
             (u1)~[:FRIEND]~(u2)
      """
    When executing query:
      """
      MATCH (a:Peer)~[:FRIEND]~(b:Peer)
      WHERE a.name = 'north'
      RETURN b.name AS name
      """
    Then the result should be, in any order:
      | name    |
      | 'south' |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g043/full-edge-left-or-right (ISO subclauses 16.7)
  @G043 @clause-16.7
  Scenario: [optional/g043/full-edge-left-or-right] A full edge pattern with an arrowhead at each end walks either way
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
      MATCH (a:Step)<-[:LINK]->(b:Step)
      WHERE a.step = 2
      RETURN b.step AS step
      """
    Then the result should be, in any order:
      | step |
      | 1    |
      | 3    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/gh02/full-edge-left-or-undirected (ISO subclauses 16.7)
  @G043 @GH02 @clause-16.7
  Scenario: [optional/gh02/full-edge-left-or-undirected] A tilde at the far end of a left-pointing edge admits an undirected one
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
      MATCH (a:Step)<~[:LINK]~(b:Step)
      WHERE a.step = 1
      RETURN b.step AS step
      """
    Then the result should be, in any order:
      | step |
      | 0    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/gh02/full-edge-undirected-or-right (ISO subclauses 16.7)
  @G043 @GH02 @clause-16.7
  Scenario: [optional/gh02/full-edge-undirected-or-right] A tilde at the near end of a right-pointing edge admits an undirected one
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
      MATCH (a:Step)~[:LINK]~>(b:Step)
      WHERE a.step = 1
      RETURN b.step AS step
      """
    Then the result should be, in any order:
      | step |
      | 2    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g045/abbreviated-edge-left-or-undirected (ISO subclauses 16.7)
  @G045 @GH02 @clause-16.7
  Scenario: [optional/g045/abbreviated-edge-left-or-undirected] The reversed tilde arrow is the abbreviation of the left or undirected edge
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
      MATCH (a:Step)<~(b:Step)
      WHERE a.step = 1
      RETURN b.step AS step
      """
    Then the result should be, in any order:
      | step |
      | 0    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g045/abbreviated-edge-undirected-or-right (ISO subclauses 16.7)
  @G045 @GH02 @clause-16.7
  Scenario: [optional/g045/abbreviated-edge-undirected-or-right] The tilde arrow is the abbreviation of the undirected or right edge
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
      MATCH (a:Step)~>(b:Step)
      WHERE a.step = 1
      RETURN b.step AS step
      """
    Then the result should be, in any order:
      | step |
      | 2    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g045/abbreviated-edge-undirected (ISO subclauses 16.7)
  @G045 @GH02 @clause-16.7
  Scenario: [optional/g045/abbreviated-edge-undirected] A lone tilde is the abbreviation of the undirected edge
    Given an empty graph
    And having executed:
      """
      INSERT (u1:Peer {name: 'north'}),
             (u2:Peer {name: 'south'}),
             (u1)~[:FRIEND]~(u2)
      """
    When executing query:
      """
      MATCH (a:Peer)~(b:Peer)
      WHERE a.name = 'north'
      RETURN b.name AS name
      """
    Then the result should be, in any order:
      | name    |
      | 'south' |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g045/abbreviated-edge-any-direction (ISO subclauses 16.7)
  @G045 @clause-16.7
  Scenario: [optional/g045/abbreviated-edge-any-direction] A lone minus sign is the abbreviation of the any-direction edge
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
      MATCH (a:Step)-(b:Step)
      WHERE a.step = 2
      RETURN b.step AS step
      """
    Then the result should be, in any order:
      | step |
      | 1    |
      | 3    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g080/simplified-defaulting-left (ISO subclauses 16.12)
  @G080 @clause-16.12
  Scenario: [optional/g080/simplified-defaulting-left] A simplified path pattern may point left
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
      MATCH (a:Step)<-/ LINK /-(b:Step)
      WHERE a.step = 1
      RETURN b.step AS step
      """
    Then the result should be, in any order:
      | step |
      | 0    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g039/simplified-defaulting-left-or-right (ISO subclauses 16.12)
  @G039 @clause-16.12
  Scenario: [optional/g039/simplified-defaulting-left-or-right] A simplified path pattern with an arrowhead at each end walks either way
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
      MATCH (a:Step)<-/ LINK /->(b:Step)
      WHERE a.step = 1
      RETURN b.step AS step
      """
    Then the result should be, in any order:
      | step |
      | 0    |
      | 2    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g039/simplified-defaulting-undirected (ISO subclauses 16.12)
  @G039 @GH02 @clause-16.12
  Scenario: [optional/g039/simplified-defaulting-undirected] A simplified path pattern written in tildes walks undirected edges
    Given an empty graph
    And having executed:
      """
      INSERT (u1:Peer {name: 'north'}),
             (u2:Peer {name: 'south'}),
             (u1)~[:FRIEND]~(u2)
      """
    When executing query:
      """
      MATCH (a:Peer)~/ FRIEND /~(b:Peer)
      WHERE a.name = 'north'
      RETURN b.name AS name
      """
    Then the result should be, in any order:
      | name    |
      | 'south' |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g039/simplified-defaulting-undirected-or-right (ISO subclauses 16.12)
  @G039 @GH02 @clause-16.12
  Scenario: [optional/g039/simplified-defaulting-undirected-or-right] A simplified path pattern may open with a tilde and close with an arrow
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
      MATCH (a:Step)~/ LINK /~>(b:Step)
      WHERE a.step = 1
      RETURN b.step AS step
      """
    Then the result should be, in any order:
      | step |
      | 2    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g039/simplified-defaulting-left-or-undirected (ISO subclauses 16.12)
  @G039 @GH02 @clause-16.12
  Scenario: [optional/g039/simplified-defaulting-left-or-undirected] A simplified path pattern may open with an arrow and close with a tilde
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
      MATCH (a:Step)<~/ LINK /~(b:Step)
      WHERE a.step = 1
      RETURN b.step AS step
      """
    Then the result should be, in any order:
      | step |
      | 0    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g074/wildcard-label (ISO subclauses 16.8)
  @G074 @clause-16.8
  Scenario: [optional/g074/wildcard-label] The wildcard label matches an element whatever its labels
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
      MATCH (x:%)
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 7 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g004/path-variable (ISO subclauses 16.4, 20.13)
  @G004 @clause-16.4
  Scenario: [optional/g004/path-variable] A path variable declaration binds the whole path as a value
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
      MATCH pv = (a:Step)-[:LINK]->(b:Step)
      RETURN COUNT(pv) AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g004/path-variable-in-a-yield-clause (ISO subclauses 16.14, 16.4)
  @G004 @GQ19 @clause-16.4 @clause-16.9 @clause-16.14
  Scenario: [optional/g004/path-variable-in-a-yield-clause] A yield clause may export a path variable and not the elements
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
      MATCH pv = (a:Step)-[:LINK]->(b:Step)
      YIELD pv
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g038/parenthesized-path-pattern (ISO subclauses 16.7)
  @G038 @clause-16.7
  Scenario: [optional/g038/parenthesized-path-pattern] A parenthesized path pattern groups a path expression without changing it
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
      MATCH (a:Step)((x:Step)-[:LINK]->(y:Step))(b:Step)
      WHERE a.step = 0
      RETURN b.step AS step
      """
    Then the result should be, in any order:
      | step |
      | 1    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g036/quantified-edge-fixed (ISO subclauses 16.11)
  @G036 @G060 @clause-16.11
  Scenario: [optional/g036/quantified-edge-fixed] A fixed quantifier on an edge pattern repeats it exactly n times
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
      MATCH (a:Step)-[:LINK]->{2}(b:Step)
      WHERE a.step = 0
      RETURN b.step AS step
      """
    Then the result should be, in any order:
      | step |
      | 2    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g060/quantified-edge-bounded (ISO subclauses 16.11)
  @G060 @G036 @clause-16.11
  Scenario: [optional/g060/quantified-edge-bounded] A general quantifier with both bounds repeats an edge pattern within a range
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
      MATCH (a:Step)-[:LINK]->{1,3}(b:Step)
      WHERE a.step = 0
      RETURN b.step AS step
      """
    Then the result should be, in any order:
      | step |
      | 1    |
      | 2    |
      | 3    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g061/quantified-edge-unbounded (ISO subclauses 16.11)
  @G061 @G036 @clause-16.11
  Scenario: [optional/g061/quantified-edge-unbounded] The plus quantifier repeats an edge pattern as far as the graph allows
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
      MATCH (a:Step)-[:LINK]->+(b:Step)
      WHERE a.step = 0
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g035/quantified-path (ISO subclauses 16.7, 16.11)
  @G035 @G038 @G060 @clause-16.7 @clause-16.11
  Scenario: [optional/g035/quantified-path] A quantifier on a parenthesized path repeats a multi-element pattern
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
      MATCH (a:Step)((x:Step)-[:LINK]->(y:Step)){2}(b:Step)
      WHERE a.step = 0
      RETURN b.step AS step
      """
    Then the result should be, in any order:
      | step |
      | 2    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g037/questioned-path (ISO subclauses 16.7)
  @G037 @G038 @clause-16.7
  Scenario: [optional/g037/questioned-path] A questioned path makes a path factor optional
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
      MATCH (a:Step)((x:Step)-[:LINK]->(y:Step))?(b:Step)
      WHERE a.step = 0
      RETURN b.step AS step
      """
    Then the result should be, in any order:
      | step |
      | 0    |
      | 1    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g010/walk-path-mode (ISO subclauses 16.6, 4.11.7)
  @G010 @clause-16.6
  Scenario: [optional/g010/walk-path-mode] The WALK path mode places no constraint on repetition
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
      MATCH WALK (a:Step)-[:LINK]->(b:Step)
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g014/explicit-paths-keyword (ISO subclauses 16.6)
  @G014 @G010 @clause-16.6
  Scenario: [optional/g014/explicit-paths-keyword] The PATH keyword may follow a path mode without changing the result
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
      MATCH WALK PATHS (a:Step)-[:LINK]->(b:Step)
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g011/trail-path-mode (ISO subclauses 16.6, 4.11.7)
  @G011 @G061 @G036 @clause-16.6
  Scenario: [optional/g011/trail-path-mode] TRAIL forbids a path from using one edge twice
    Given an empty graph
    And having executed:
      """
      INSERT (t1:Step {step: 1}),
             (t2:Step {step: 2}),
             (t3:Step {step: 3}),
             (t1)-[:LINK]->(t2),
             (t2)-[:LINK]->(t3),
             (t3)-[:LINK]->(t1)
      """
    When executing query:
      """
      MATCH TRAIL (a:Step)-[:LINK]->+(b:Step)
      WHERE a.step = 1
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 3 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g012/simple-path-mode (ISO subclauses 16.6, 4.11.7)
  @G012 @G061 @G036 @clause-16.6
  Scenario: [optional/g012/simple-path-mode] SIMPLE forbids a repeated node except where the path closes on itself
    Given an empty graph
    And having executed:
      """
      INSERT (t1:Step {step: 1}),
             (t2:Step {step: 2}),
             (t3:Step {step: 3}),
             (t1)-[:LINK]->(t2),
             (t2)-[:LINK]->(t3),
             (t3)-[:LINK]->(t1)
      """
    When executing query:
      """
      MATCH SIMPLE (a:Step)-[:LINK]->+(b:Step)
      WHERE a.step = 1
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 3 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g013/acyclic-path-mode (ISO subclauses 16.6, 4.11.7)
  @G013 @G061 @G036 @clause-16.6
  Scenario: [optional/g013/acyclic-path-mode] ACYCLIC forbids a repeated node anywhere, including the closing one
    Given an empty graph
    And having executed:
      """
      INSERT (t1:Step {step: 1}),
             (t2:Step {step: 2}),
             (t3:Step {step: 3}),
             (t1)-[:LINK]->(t2),
             (t2)-[:LINK]->(t3),
             (t3)-[:LINK]->(t1)
      """
    When executing query:
      """
      MATCH ACYCLIC (a:Step)-[:LINK]->+(b:Step)
      WHERE a.step = 1
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 2 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g015/all-path-search (ISO subclauses 16.6, 4.11.8)
  @G015 @clause-16.6
  Scenario: [optional/g015/all-path-search] An explicit ALL prefix keeps every path the pattern matches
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
      MATCH ALL (a:Step)-[:LINK]->(b:Step)
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g016/any-path-search (ISO subclauses 16.6, 4.11.8)
  @G016 @G061 @G036 @clause-16.6
  Scenario: [optional/g016/any-path-search] ANY keeps one path per group of endpoints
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
      MATCH ANY (a:Step)-[:LINK]->+(b:Step)
      WHERE a.step = 0 AND b.step = 5
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g017/all-shortest-path-search (ISO subclauses 16.6, 4.11.8)
  @G017 @G061 @G036 @clause-16.6
  Scenario: [optional/g017/all-shortest-path-search] ALL SHORTEST keeps every path of the shortest length between endpoints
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
      MATCH ALL SHORTEST (a:Step)-[:LINK]->+(b:Step)
      WHERE a.step = 0 AND b.step = 5
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g018/any-shortest-path-search (ISO subclauses 16.6, 22.4, 4.11.8)
  @G018 @G061 @G036 @clause-16.6
  Scenario: [optional/g018/any-shortest-path-search] ANY SHORTEST keeps one path of the shortest length between endpoints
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
      MATCH ANY SHORTEST (a:Step)-[:LINK]->+(b:Step)
      WHERE a.step = 0 AND b.step = 5
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g019/counted-shortest-path-search (ISO subclauses 16.6, 4.11.8)
  @G019 @G061 @G036 @clause-16.6
  Scenario: [optional/g019/counted-shortest-path-search] SHORTEST n keeps at most n of the shortest paths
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
      MATCH SHORTEST 2 (a:Step)-[:LINK]->+(b:Step)
      WHERE a.step = 0 AND b.step = 5
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g015/all-path-search-over-several-lengths (ISO subclauses 16.6, 4.11.8)
  @G015 @G061 @G036 @clause-16.6
  Scenario: [optional/g015/all-path-search-over-several-lengths] ALL keeps every path however many lengths there are between the endpoints
    Given an empty graph
    And having executed:
      """
      INSERT (r0:Step {step: 0}),
             (r1:Step {step: 1}),
             (r2:Step {step: 2}),
             (r3:Step {step: 3}),
             (r4:Step {step: 4}),
             (r5:Step {step: 5}),
             (r6:Step {step: 6}),
             (r0)-[:LINK]->(r6),
             (r0)-[:LINK]->(r1),
             (r1)-[:LINK]->(r6),
             (r0)-[:LINK]->(r2),
             (r2)-[:LINK]->(r6),
             (r0)-[:LINK]->(r3),
             (r3)-[:LINK]->(r4),
             (r4)-[:LINK]->(r5),
             (r5)-[:LINK]->(r6)
      """
    When executing query:
      """
      MATCH ALL PATHS (a:Step)-[:LINK]->+(b:Step)
      WHERE a.step = 0 AND b.step = 6
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 4 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g016/any-path-search-counted (ISO subclauses 16.6, 4.11.8)
  @G016 @G061 @G036 @clause-16.6
  Scenario: [optional/g016/any-path-search-counted] ANY n keeps at most n paths per group of endpoints
    Given an empty graph
    And having executed:
      """
      INSERT (r0:Step {step: 0}),
             (r1:Step {step: 1}),
             (r2:Step {step: 2}),
             (r3:Step {step: 3}),
             (r4:Step {step: 4}),
             (r5:Step {step: 5}),
             (r6:Step {step: 6}),
             (r0)-[:LINK]->(r6),
             (r0)-[:LINK]->(r1),
             (r1)-[:LINK]->(r6),
             (r0)-[:LINK]->(r2),
             (r2)-[:LINK]->(r6),
             (r0)-[:LINK]->(r3),
             (r3)-[:LINK]->(r4),
             (r4)-[:LINK]->(r5),
             (r5)-[:LINK]->(r6)
      """
    When executing query:
      """
      MATCH ANY 2 PATHS (a:Step)-[:LINK]->+(b:Step)
      WHERE a.step = 0 AND b.step = 6
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 2 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g019/counted-shortest-path-counts-paths (ISO subclauses 16.6, 4.11.8)
  @G019 @G061 @G036 @clause-16.6
  Scenario: [optional/g019/counted-shortest-path-counts-paths] SHORTEST n counts paths, so it may keep some of a length and not the rest
    Given an empty graph
    And having executed:
      """
      INSERT (r0:Step {step: 0}),
             (r1:Step {step: 1}),
             (r2:Step {step: 2}),
             (r3:Step {step: 3}),
             (r4:Step {step: 4}),
             (r5:Step {step: 5}),
             (r6:Step {step: 6}),
             (r0)-[:LINK]->(r6),
             (r0)-[:LINK]->(r1),
             (r1)-[:LINK]->(r6),
             (r0)-[:LINK]->(r2),
             (r2)-[:LINK]->(r6),
             (r0)-[:LINK]->(r3),
             (r3)-[:LINK]->(r4),
             (r4)-[:LINK]->(r5),
             (r5)-[:LINK]->(r6)
      """
    When executing query:
      """
      MATCH SHORTEST 2 PATHS (a:Step)-[:LINK]->+(b:Step)
      WHERE a.step = 0 AND b.step = 6
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 2 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g020/counted-shortest-group-search (ISO subclauses 16.6, 4.11.8)
  @G020 @G061 @G036 @clause-16.6
  Scenario: [optional/g020/counted-shortest-group-search] SHORTEST n GROUPS counts lengths and keeps every path of each
    Given an empty graph
    And having executed:
      """
      INSERT (r0:Step {step: 0}),
             (r1:Step {step: 1}),
             (r2:Step {step: 2}),
             (r3:Step {step: 3}),
             (r4:Step {step: 4}),
             (r5:Step {step: 5}),
             (r6:Step {step: 6}),
             (r0)-[:LINK]->(r6),
             (r0)-[:LINK]->(r1),
             (r1)-[:LINK]->(r6),
             (r0)-[:LINK]->(r2),
             (r2)-[:LINK]->(r6),
             (r0)-[:LINK]->(r3),
             (r3)-[:LINK]->(r4),
             (r4)-[:LINK]->(r5),
             (r5)-[:LINK]->(r6)
      """
    When executing query:
      """
      MATCH SHORTEST 2 GROUPS (a:Step)-[:LINK]->+(b:Step)
      WHERE a.step = 0 AND b.step = 6
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 3 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g006/keep-path-mode-prefix (ISO subclauses 16.9, 16.6)
  @G006 @G013 @G061 @G036 @clause-16.6 @clause-16.9
  Scenario: [optional/g006/keep-path-mode-prefix] A KEEP carrying a path mode says it for the patterns in front of it
    Given an empty graph
    And having executed:
      """
      INSERT (t1:Step {step: 1}),
             (t2:Step {step: 2}),
             (t3:Step {step: 3}),
             (t1)-[:LINK]->(t2),
             (t2)-[:LINK]->(t3),
             (t3)-[:LINK]->(t1)
      """
    When executing query:
      """
      MATCH (a:Step)-[:LINK]->+(b:Step) KEEP ACYCLIC
      WHERE a.step = 1
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 2 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g007/keep-path-search-prefix (ISO subclauses 16.9, 16.6)
  @G007 @G020 @G061 @G036 @clause-16.6 @clause-16.9
  Scenario: [optional/g007/keep-path-search-prefix] A KEEP carrying a path search says which paths the patterns keep
    Given an empty graph
    And having executed:
      """
      INSERT (r0:Step {step: 0}),
             (r1:Step {step: 1}),
             (r2:Step {step: 2}),
             (r3:Step {step: 3}),
             (r4:Step {step: 4}),
             (r5:Step {step: 5}),
             (r6:Step {step: 6}),
             (r0)-[:LINK]->(r6),
             (r0)-[:LINK]->(r1),
             (r1)-[:LINK]->(r6),
             (r0)-[:LINK]->(r2),
             (r2)-[:LINK]->(r6),
             (r0)-[:LINK]->(r3),
             (r3)-[:LINK]->(r4),
             (r4)-[:LINK]->(r5),
             (r5)-[:LINK]->(r6)
      """
    When executing query:
      """
      MATCH (a:Step)-[:LINK]->+(b:Step) KEEP SHORTEST 2 GROUPS
      WHERE a.step = 0 AND b.step = 6
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 3 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g007/keep-reaches-every-pattern (ISO subclauses 16.9, 16.6)
  @G007 @G018 @G061 @G036 @clause-16.6 @clause-16.9
  Scenario: [optional/g007/keep-reaches-every-pattern] A KEEP says its prefix for every pattern of the list and not the last one
    Given an empty graph
    And having executed:
      """
      INSERT (r0:Step {step: 0}),
             (r1:Step {step: 1}),
             (r2:Step {step: 2}),
             (r3:Step {step: 3}),
             (r4:Step {step: 4}),
             (r5:Step {step: 5}),
             (r6:Step {step: 6}),
             (r0)-[:LINK]->(r6),
             (r0)-[:LINK]->(r1),
             (r1)-[:LINK]->(r6),
             (r0)-[:LINK]->(r2),
             (r2)-[:LINK]->(r6),
             (r0)-[:LINK]->(r3),
             (r3)-[:LINK]->(r4),
             (r4)-[:LINK]->(r5),
             (r5)-[:LINK]->(r6)
      """
    When executing query:
      """
      MATCH (a:Step)-[:LINK]->+(b:Step), (a)-[:LINK]->+(c:Step) KEEP ANY SHORTEST
      WHERE b.step = 6 AND c.step = 6 AND a.step = 0
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g032/path-pattern-union (ISO subclauses 16.7)
  @G032 @clause-16.7
  Scenario: [optional/g032/path-pattern-union] A path pattern union matches either alternative and binds the same variables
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
      MATCH (a:Person)-[:KNOWS]->(b) | (a:Person)-[:WORKS_AT]->(b)
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 8 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g030/path-multiset-alternation (ISO subclauses 16.7)
  @G030 @clause-16.7
  Scenario: [optional/g030/path-multiset-alternation] Multiset alternation keeps the matches of both operands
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
      MATCH (a:Person)-[:KNOWS]->(b) |+| (a:Person)-[:WORKS_AT]->(b)
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 8 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g041/non-local-element-predicate (ISO subclauses 16.4)
  @G041 @clause-16.4
  Scenario: [optional/g041/non-local-element-predicate] An element pattern predicate may read a variable bound elsewhere in the pattern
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
      MATCH (a:Step)-[:LINK]->(b:Step WHERE b.step > a.step)
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g080/simplified-path-pattern (ISO subclauses 16.12)
  @G080 @clause-16.12
  Scenario: [optional/g080/simplified-path-pattern] A simplified path pattern spells a labelled traversal without brackets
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
      MATCH (a:Step)-/ LINK /->(b:Step)
      WHERE a.step = 0
      RETURN b.step AS step
      """
    Then the result should be, in any order:
      | step |
      | 1    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g002/different-edges-match-mode (ISO subclauses 16.4, 4.11.9)
  @G002 @clause-16.4
  Scenario: [optional/g002/different-edges-match-mode] DIFFERENT EDGES forbids one path from binding an edge twice
    Given an empty graph
    And having executed:
      """
      INSERT (t1:Step {step: 1}),
             (t2:Step {step: 2}),
             (t3:Step {step: 3}),
             (t1)-[:LINK]->(t2),
             (t2)-[:LINK]->(t3),
             (t3)-[:LINK]->(t1)
      """
    When executing query:
      """
      MATCH DIFFERENT EDGES (a:Step)-[:LINK]->(b:Step)-[:LINK]->(c:Step)
      WHERE a.step = 1
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g002/different-edge-bindings-match-mode (ISO subclauses 16.4, 4.11.9)
  @G002 @clause-16.4
  Scenario: [optional/g002/different-edge-bindings-match-mode] DIFFERENT EDGE BINDINGS is the long spelling of the same match mode
    Given an empty graph
    And having executed:
      """
      INSERT (t1:Step {step: 1}),
             (t2:Step {step: 2}),
             (t3:Step {step: 3}),
             (t1)-[:LINK]->(t2),
             (t2)-[:LINK]->(t3),
             (t3)-[:LINK]->(t1)
      """
    When executing query:
      """
      MATCH DIFFERENT EDGE BINDINGS (a:Step)-[:LINK]->(b:Step)-[:LINK]->(c:Step)
      WHERE a.step = 1
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g003/repeatable-elements-match-mode (ISO subclauses 16.4, 4.11.9)
  @G003 @clause-16.4
  Scenario: [optional/g003/repeatable-elements-match-mode] REPEATABLE ELEMENTS lifts the edge distinctness a match imposes
    Given an empty graph
    And having executed:
      """
      INSERT (t1:Step {step: 1}),
             (t2:Step {step: 2}),
             (t3:Step {step: 3}),
             (t1)-[:LINK]->(t2),
             (t2)-[:LINK]->(t3),
             (t3)-[:LINK]->(t1)
      """
    When executing query:
      """
      MATCH REPEATABLE ELEMENTS (a:Step)-[:LINK]->(b:Step)-[:LINK]->(c:Step)
      WHERE a.step = 1
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g003/repeatable-element-bindings-match-mode (ISO subclauses 16.4, 4.11.9)
  @G003 @clause-16.4
  Scenario: [optional/g003/repeatable-element-bindings-match-mode] REPEATABLE ELEMENT BINDINGS is the long spelling of the same match mode
    Given an empty graph
    And having executed:
      """
      INSERT (t1:Step {step: 1}),
             (t2:Step {step: 2}),
             (t3:Step {step: 3}),
             (t1)-[:LINK]->(t2),
             (t2)-[:LINK]->(t3),
             (t3)-[:LINK]->(t1)
      """
    When executing query:
      """
      MATCH REPEATABLE ELEMENT BINDINGS (a:Step)-[:LINK]->(b:Step)-[:LINK]->(c:Step)
      WHERE a.step = 1
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g100/element-id (ISO subclauses 20.10)
  @G100 @clause-20.10
  Scenario: [optional/g100/element-id] ELEMENT_ID returns an identifier for an element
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
      WHERE p.name = 'Alice'
      RETURN ELEMENT_ID(p) IS NOT NULL AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g110/is-directed-predicate (ISO subclauses 19.8)
  @G110 @clause-19.8
  Scenario: [optional/g110/is-directed-predicate] IS DIRECTED is true of an edge stored with a direction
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
      MATCH (p:Person)-[k:KNOWS]->(q:Person)
      WHERE k IS DIRECTED
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g111/is-labeled-predicate (ISO subclauses 19.9)
  @G111 @clause-19.9
  Scenario: [optional/g111/is-labeled-predicate] IS LABELED tests a label expression against a bound element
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
      MATCH (x)
      WHERE x IS LABELED Person
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g111/labeled-predicate-written-with-a-colon (ISO subclauses 19.9)
  @G111 @clause-19.9
  Scenario: [optional/g111/labeled-predicate-written-with-a-colon] A colon is the other spelling of the IS LABELED predicate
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
      MATCH (x)
      WHERE x:Person
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g112/is-source-of-predicate (ISO subclauses 19.10)
  @G112 @clause-19.10
  Scenario: [optional/g112/is-source-of-predicate] IS SOURCE OF relates a node to an edge it starts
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
      MATCH (p:Person)-[k:KNOWS]->(q:Person)
      WHERE p IS SOURCE OF k
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g112/is-destination-of-predicate (ISO subclauses 19.10)
  @G112 @clause-19.10
  Scenario: [optional/g112/is-destination-of-predicate] IS DESTINATION OF relates a node to an edge it ends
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
      MATCH (p:Person)-[k:KNOWS]->(q:Person)
      WHERE q IS DESTINATION OF k AND p IS NOT DESTINATION OF k
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g113/all-different-predicate (ISO subclauses 19.11)
  @G113 @clause-19.11
  Scenario: [optional/g113/all-different-predicate] ALL_DIFFERENT is true when every named element is a distinct element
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
      MATCH (p:Person)-[:KNOWS]->(q:Person)-[:KNOWS]->(r:Person)
      WHERE ALL_DIFFERENT(p, q, r)
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 4 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g114/same-predicate (ISO subclauses 19.12)
  @G114 @clause-19.12
  Scenario: [optional/g114/same-predicate] SAME is true when every named element is the same element
    Given an empty graph
    And having executed:
      """
      INSERT (s1:Peer {name: 'solo'}),
             (s1)-[:FRIEND]->(s1)
      """
    When executing query:
      """
      MATCH (x:Peer)-[:FRIEND]->(y:Peer)
      WHERE SAME(x, y)
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/ge09/horizontal-aggregation (ISO subclauses 22.7, 20.9)
  @GE09 @G035 @G038 @clause-20.9
  Scenario: [optional/ge09/horizontal-aggregation] An aggregate over a group variable folds one row's group into a value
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
      MATCH (a:Step)((x:Step)-[:LINK]->(y:Step)){2}(b:Step)
      WHERE a.step = 0
      RETURN SUM(y.step) AS total
      """
    Then the result should be, in order:
      | total |
      | 3     |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/gq17/group-variable-element-wise (ISO subclauses 22.7, 20.11)
  @GQ17 @G035 @G038 @clause-20.11
  Scenario: [optional/gq17/group-variable-element-wise] A property read on a group variable answers with a list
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
      MATCH (a:Step)((x:Step)-[:LINK]->(y:Step)){2}(b:Step)
      WHERE a.step = 0
      RETURN y.step AS steps
      """
    Then the result should be, in order:
      | steps  |
      | [1, 2] |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g115/property-exists-predicate (ISO subclauses 19.13)
  @G115 @clause-19.13
  Scenario: [optional/g115/property-exists-predicate] PROPERTY_EXISTS tests for a property without reading its value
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
      WHERE PROPERTY_EXISTS(p, name)
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g005/path-search-prefix-on-a-pattern (ISO subclauses 16.6)
  @G005 @clause-16.6
  Scenario: [optional/g005/path-search-prefix-on-a-pattern] A path search prefix written on the pattern keeps one path per pair of endpoints
    Given an empty graph
    And having executed:
      """
      INSERT (r0:Step {step: 0}),
             (r1:Step {step: 1}),
             (r2:Step {step: 2}),
             (r3:Step {step: 3}),
             (r4:Step {step: 4}),
             (r5:Step {step: 5}),
             (r6:Step {step: 6}),
             (r0)-[:LINK]->(r6),
             (r0)-[:LINK]->(r1),
             (r1)-[:LINK]->(r6),
             (r0)-[:LINK]->(r2),
             (r2)-[:LINK]->(r6),
             (r0)-[:LINK]->(r3),
             (r3)-[:LINK]->(r4),
             (r4)-[:LINK]->(r5),
             (r5)-[:LINK]->(r6)
      """
    When executing query:
      """
      MATCH ANY SHORTEST (a:Step)-[:LINK]->+(b:Step)
      WHERE a.step = 0 AND b.step = 6
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g031/multiset-alternation-of-variable-length-operands (ISO subclauses 16.7)
  @G031 @clause-16.7
  Scenario: [optional/g031/multiset-alternation-of-variable-length-operands] Multiset alternation keeps a path once per operand that matched it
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
      MATCH (a:Step)-[:LINK]->{1,2}(b:Step) |+| (a:Step)-[:LINK]->{2}(b:Step)
      WHERE a.step = 0
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 3 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g033/path-union-of-variable-length-operands (ISO subclauses 16.7)
  @G033 @clause-16.7
  Scenario: [optional/g033/path-union-of-variable-length-operands] Path pattern union keeps a path found by both operands once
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
      MATCH (a:Step)-[:LINK]->{1,2}(b:Step) | (a:Step)-[:LINK]->{2}(b:Step)
      WHERE a.step = 0
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 2 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g039/simplified-pattern-full-defaulting (ISO subclauses 16.12)
  @G039 @clause-16.12
  Scenario: [optional/g039/simplified-pattern-full-defaulting] A simplified path pattern between two plain bars walks an edge either way round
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
      MATCH (a:Step)-/ LINK /-(b:Step)
      WHERE a.step = 2
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 2 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g082/simplified-pattern-basic-override (ISO subclauses 16.12)
  @G082 @clause-16.12
  Scenario: [optional/g082/simplified-pattern-basic-override] An arrowhead behind a label in a simplified pattern overrides the arrow around it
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
      MATCH (a:Step)-/ LINK> /-(b:Step)
      WHERE a.step = 2
      RETURN b.step AS step
      """
    Then the result should be, in order:
      | step |
      | 3    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g081/simplified-pattern-full-override (ISO subclauses 16.12)
  @G081 @clause-16.12
  Scenario: [optional/g081/simplified-pattern-full-override] An arrowhead in front of a label in a simplified pattern points the step the other way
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
      MATCH (a:Step)-/ <LINK /-(b:Step)
      WHERE a.step = 2
      RETURN b.step AS step
      """
    Then the result should be, in order:
      | step |
      | 1    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g080/simplified-contents-concatenation (ISO subclauses 16.12)
  @G080 @clause-16.12
  Scenario: [optional/g080/simplified-contents-concatenation] Two labels written against each other inside the slashes are two steps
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
      MATCH (a:Step)-/ LINK LINK /->(b:Step)
      WHERE a.step = 0
      RETURN b.step AS step
      """
    Then the result should be, in order:
      | step |
      | 2    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g080/simplified-contents-union (ISO subclauses 16.12)
  @G080 @clause-16.12
  Scenario: [optional/g080/simplified-contents-union] A bar inside the slashes is either label on the one step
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
      MATCH (a:Step)-/ LINK | LINK /->(b:Step)
      WHERE a.step = 0
      RETURN b.step AS step
      """
    Then the result should be, in order:
      | step |
      | 1    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g080/simplified-contents-in-parentheses (ISO subclauses 16.12)
  @G080 @clause-16.12
  Scenario: [optional/g080/simplified-contents-in-parentheses] Parentheses inside the slashes group a stretch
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
      MATCH (a:Step)-/ (LINK LINK) /->(b:Step)
      WHERE a.step = 0
      RETURN b.step AS step
      """
    Then the result should be, in order:
      | step |
      | 2    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g080/simplified-contents-quantified (ISO subclauses 16.12)
  @G080 @G036 @clause-16.11 @clause-16.12
  Scenario: [optional/g080/simplified-contents-quantified] A quantifier inside the slashes counts the steps it is written behind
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
      MATCH (a:Step)-/ LINK{2} /->(b:Step)
      WHERE a.step = 0
      RETURN b.step AS step
      """
    Then the result should be, in order:
      | step |
      | 2    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g080/simplified-contents-questioned (ISO subclauses 16.12)
  @G080 @G037 @clause-16.12
  Scenario: [optional/g080/simplified-contents-questioned] A question mark inside the slashes makes the step optional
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
      MATCH (a:Step)-/ LINK? /->(b:Step)
      WHERE a.step = 0
      RETURN b.step AS step
      """
    Then the result should be, in any order:
      | step |
      | 0    |
      | 1    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g081/simplified-override-left-or-right (ISO subclauses 16.12)
  @G081 @clause-16.12
  Scenario: [optional/g081/simplified-override-left-or-right] A step written between two arrowheads walks either way whatever the arrow said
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
      MATCH (a:Step)-/ <LINK> /-(b:Step)
      WHERE a.step = 2
      RETURN b.step AS step
      """
    Then the result should be, in any order:
      | step |
      | 1    |
      | 3    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g081/simplified-override-any-direction (ISO subclauses 16.12)
  @G081 @clause-16.12
  Scenario: [optional/g081/simplified-override-any-direction] A minus sign in front of a step says the step may go either way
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
      MATCH (a:Step)-/ -LINK /->(b:Step)
      WHERE a.step = 2
      RETURN b.step AS step
      """
    Then the result should be, in any order:
      | step |
      | 1    |
      | 3    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g081/simplified-override-undirected (ISO subclauses 16.12)
  @G081 @GH02 @clause-16.12
  Scenario: [optional/g081/simplified-override-undirected] A tilde in front of a step asks for an edge with no direction
    Given an empty graph
    And having executed:
      """
      INSERT (u1:Peer {name: 'north'}),
             (u2:Peer {name: 'south'}),
             (u1)~[:FRIEND]~(u2)
      """
    When executing query:
      """
      MATCH (a:Peer)-/ ~FRIEND /-(b:Peer)
      WHERE a.name = 'north'
      RETURN b.name AS name
      """
    Then the result should be, in order:
      | name    |
      | 'south' |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g081/simplified-override-left-or-undirected (ISO subclauses 16.12)
  @G081 @GH02 @clause-16.12
  Scenario: [optional/g081/simplified-override-left-or-undirected] A step may ask for an edge that points left or has no direction
    Given an empty graph
    And having executed:
      """
      INSERT (u1:Peer {name: 'north'}),
             (u2:Peer {name: 'south'}),
             (u1)~[:FRIEND]~(u2)
      """
    When executing query:
      """
      MATCH (a:Peer)-/ <~FRIEND /-(b:Peer)
      WHERE a.name = 'south'
      RETURN b.name AS name
      """
    Then the result should be, in order:
      | name    |
      | 'north' |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g081/simplified-override-undirected-or-right (ISO subclauses 16.12)
  @G081 @GH02 @clause-16.12
  Scenario: [optional/g081/simplified-override-undirected-or-right] A step may ask for an edge that points right or has no direction
    Given an empty graph
    And having executed:
      """
      INSERT (u1:Peer {name: 'north'}),
             (u2:Peer {name: 'south'}),
             (u1)~[:FRIEND]~(u2)
      """
    When executing query:
      """
      MATCH (a:Peer)-/ ~FRIEND> /-(b:Peer)
      WHERE a.name = 'north'
      RETURN b.name AS name
      """
    Then the result should be, in order:
      | name    |
      | 'south' |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g080/simplified-contents-multiset-alternation (ISO subclauses 16.12)
  @G080 @G030 @clause-16.12
  Scenario: [optional/g080/simplified-contents-multiset-alternation] A multiset alternation inside the slashes keeps both walks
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
      MATCH (a:Step)-/ LINK |+| LINK /->(b:Step)
      WHERE a.step = 0
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 2 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g080/simplified-contents-conjunction (ISO subclauses 16.12)
  @G080 @clause-16.12
  Scenario: [optional/g080/simplified-contents-conjunction] An ampersand inside the slashes asks for a step wearing both labels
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
      MATCH (a:Step)-/ LINK & LINK /->(b:Step)
      WHERE a.step = 0
      RETURN b.step AS step
      """
    Then the result should be, in order:
      | step |
      | 1    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g080/simplified-contents-negation (ISO subclauses 16.12)
  @G080 @clause-16.12
  Scenario: [optional/g080/simplified-contents-negation] An exclamation mark inside the slashes asks for a step without that label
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
      MATCH (a:Person)-/ !KNOWS /->(b)
      WHERE a.name = 'Alice'
      RETURN b.name AS name
      """
    Then the result should be, in order:
      | name   |
      | 'Acme' |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g046/adjacent-vertex-patterns (ISO subclauses 16.4)
  @G046 @clause-16.4
  Scenario: [optional/g046/adjacent-vertex-patterns] Two node patterns written against each other describe one node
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
      MATCH (a:Step)(b:Step)
      WHERE a.step = 3
      RETURN b.step AS step
      """
    Then the result should be, in order:
      | step |
      | 3    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g047/concise-edge-patterns (ISO subclauses 16.4)
  @G047 @clause-16.4
  Scenario: [optional/g047/concise-edge-patterns] An abbreviated edge pattern may be written where the full one is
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
      MATCH (a:Step)->(b:Step)
      WHERE a.step = 3
      RETURN b.step AS step
      """
    Then the result should be, in order:
      | step |
      | 4    |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g048/subpath-variable-declaration (ISO subclauses 16.11)
  @G048 @clause-16.11
  Scenario: [optional/g048/subpath-variable-declaration] A name inside a parenthesized path pattern binds a path over the stretch it holds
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
      MATCH (a:Step)(p = (x:Step)-[:LINK]->(y:Step))(b:Step)
      WHERE a.step = 0
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g049/parenthesized-path-mode-prefix (ISO subclauses 16.11)
  @G049 @clause-16.11
  Scenario: [optional/g049/parenthesized-path-mode-prefix] A path mode inside a parenthesized path pattern governs the steps it holds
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
      MATCH (a:Step)(TRAIL (x:Step)-[:LINK]->(y:Step)-[:LINK]->(z:Step))(b:Step)
      WHERE a.step = 0
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g050/parenthesized-where-clause (ISO subclauses 16.11)
  @G050 @clause-16.11
  Scenario: [optional/g050/parenthesized-where-clause] A WHERE inside a parenthesized path pattern is a condition on the stretch it holds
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
      MATCH ((x:Step)-[:LINK]->(y:Step) WHERE y.step > 3)
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 2 |

  # gql-compat @ 9de1991, corpus/suite/21-optional-pattern.yaml, case optional/g051/parenthesized-non-local-predicate (ISO subclauses 16.11)
  @G051 @clause-16.7 @clause-16.11
  Scenario: [optional/g051/parenthesized-non-local-predicate] A WHERE inside a parenthesized path pattern may read a variable bound outside it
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
      MATCH (a:Step)-[:LINK]->(m:Step)((x:Step)-[:LINK]->(y:Step) WHERE x.step > a.step)(b:Step)
      WHERE a.step = 0
      RETURN COUNT(*) AS n
      """
    Then the result should be, in order:
      | n |
      | 1 |
