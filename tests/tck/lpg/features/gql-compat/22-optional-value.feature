# Translated from gql-compat @ 9de1991 (https://github.com/tamnd/gql-compat),
# corpus/suite/22-optional-value.yaml, licensed Apache-2.0 (LICENSE-gql-compat in this
# directory; gql-compat states no copyright notice and has no NOTICE file).
# Changed: the cases are rewritten as scenarios of lpg's conformance runner,
# with their fixtures as INSERT statements, by
# docs/evidence/lab-sprint-3/gqlcompat_translate.py. Do not edit by hand.

Feature: gql-compat 22-optional-value

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gb02/double-minus-comment (ISO subclauses 21.3)
  @GB02 @clause-21.3
  Scenario: [optional/gb02/double-minus-comment] A line starting with two minus signs is a comment
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      -- this line is a comment
      RETURN 1 AS v
      """
    Then the result should be, in order:
      | v |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gb03/double-solidus-comment (ISO subclauses 21.3)
  @GB03 @clause-21.3
  Scenario: [optional/gb03/double-solidus-comment] A line starting with two solidi is a comment
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      // this line is a comment
      RETURN 1 AS v
      """
    Then the result should be, in order:
      | v |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gl01/hexadecimal-literal (ISO subclauses 21.2)
  @GL01 @clause-21.2
  Scenario: [optional/gl01/hexadecimal-literal] A 0x literal denotes an integer in hexadecimal
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN 0xFF AS v
      """
    Then the result should be, in order:
      | v   |
      | 255 |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gl02/octal-literal (ISO subclauses 21.2)
  @GL02 @clause-21.2
  Scenario: [optional/gl02/octal-literal] A 0o literal denotes an integer in octal
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN 0o17 AS v
      """
    Then the result should be, in order:
      | v  |
      | 15 |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gl03/binary-literal (ISO subclauses 21.2)
  @GL03 @clause-21.2
  Scenario: [optional/gl03/binary-literal] A 0b literal denotes an integer in binary
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN 0b1010 AS v
      """
    Then the result should be, in order:
      | v  |
      | 10 |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gl04/exact-number-without-suffix (ISO subclauses 21.2)
  @GL04 @clause-21.2
  Scenario: [optional/gl04/exact-number-without-suffix] A number written with a decimal point and no suffix is an exact number
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN 2.5 AS v
      """
    Then the result should be, in order:
      | v   |
      | 2.5 |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gl05/exact-number-with-suffix (ISO subclauses 21.2)
  @GL05 @clause-21.2
  Scenario: [optional/gl05/exact-number-with-suffix] The M suffix marks a literal as an exact number
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN 1.25M AS v
      """
    Then the result should be, in order:
      | v    |
      | 1.25 |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gl06/exact-number-scientific-with-suffix (ISO subclauses 21.2)
  @GL06 @clause-21.2
  Scenario: [optional/gl06/exact-number-scientific-with-suffix] Scientific notation with the M suffix is an exact number
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN 1.5E2M AS v
      """
    Then the result should be, in order:
      | v   |
      | 150 |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gl07/approximate-number-with-suffix (ISO subclauses 21.2)
  @GL07 @clause-21.2
  Scenario: [optional/gl07/approximate-number-with-suffix] The F suffix marks a literal as an approximate number
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN 2.5F AS v
      """
    Then the result should be, in order:
      | v   |
      | 2.5 |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gl08/approximate-number-scientific-with-suffix (ISO subclauses 21.2)
  @GL08 @clause-21.2
  Scenario: [optional/gl08/approximate-number-scientific-with-suffix] Scientific notation with the F suffix is an approximate number
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN 1.5E2F AS v
      """
    Then the result should be, in order:
      | v     |
      | 150.0 |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gl11/opt-out-character-escaping (ISO subclauses 21.2, 21.3)
  @GL11 @clause-21.2 @clause-21.3
  Scenario: [optional/gl11/opt-out-character-escaping] An at sign before a quoted string turns off escape processing
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN @'a\nb' AS v
      """
    Then the result should be, in order:
      | v         |
      | 'a\\\\nb' |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/ga01/binary-floating-point-arithmetic (ISO subclauses 4.16.5.5, 20.21)
  @GA01 @clause-20.8 @clause-20.21
  Scenario: [optional/ga01/binary-floating-point-arithmetic] Arithmetic on 64 bit floats rounds the way IEEE 754 says
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(0.1 AS FLOAT64) + CAST(0.2 AS FLOAT64) <> CAST(0.3 AS FLOAT64) AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/ga05/cast-string-to-integer (ISO subclauses 20.8)
  @GA05 @clause-20.8
  Scenario: [optional/ga05/cast-string-to-integer] CAST converts a character string to an integer
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST('42' AS INT) AS v
      """
    Then the result should be, in order:
      | v  |
      | 42 |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/ga05/cast-integer-to-string (ISO subclauses 20.8)
  @GA05 @clause-18.9 @clause-20.8
  Scenario: [optional/ga05/cast-integer-to-string] CAST converts an integer to a character string
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(42 AS STRING) AS v
      """
    Then the result should be, in order:
      | v    |
      | '42' |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/ga05/cast-string-to-date (ISO subclauses 20.8, 21.2)
  @GA05 @clause-20.8 @clause-21.2
  Scenario: [optional/ga05/cast-string-to-date] CAST reads a character string as a date
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST('2024-01-15' AS DATE) = DATE '2024-01-15' AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/ga05/cast-datetime-to-date (ISO subclauses 20.8, 21.2)
  @GA05 @clause-20.8 @clause-21.2
  Scenario: [optional/ga05/cast-datetime-to-date] CAST of a datetime to a date keeps the day and drops the time
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(LOCAL DATETIME '2024-01-15T13:45:00' AS DATE) = DATE '2024-01-15' AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/ga05/cast-date-to-datetime (ISO subclauses 20.8, 21.2)
  @GA05 @clause-20.8 @clause-21.2
  Scenario: [optional/ga05/cast-date-to-datetime] CAST of a date to a datetime fills the time of day with midnight
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(DATE '2024-01-15' AS LOCAL DATETIME) = LOCAL DATETIME '2024-01-15T00:00:00' AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/ga05/cast-date-to-string (ISO subclauses 20.8, 21.2)
  @GA05 @clause-20.8 @clause-21.2
  Scenario: [optional/ga05/cast-date-to-string] CAST of a date to a character string writes it the way a date is written
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(DATE '2024-01-15' AS STRING) AS v
      """
    Then the result should be, in order:
      | v            |
      | '2024-01-15' |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/ga06/value-type-predicate (ISO subclauses 19.6)
  @GA06 @clause-19.6
  Scenario: [optional/ga06/value-type-predicate] A value type predicate tests a value against a type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN (1 IS TYPED INT) AS a, ('x' IS NOT TYPED INT) AS b
      """
    Then the result should be, in order:
      | a    | b    |
      | true | true |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gf01/floor-ceiling-absolute (ISO subclauses 20.22)
  @GF01 @clause-20.22
  Scenario: [optional/gf01/floor-ceiling-absolute] FLOOR, CEIL and ABS operate on an exact number
    Given an empty graph
    And having executed:
      """
      INSERT (v1:Datum {n: 1, x: 0.5e0, flag: TRUE, tag: 'alpha'}),
             (v2:Datum {n: 2, x: 1.5e0, flag: FALSE, tag: 'beta'}),
             (v3:Datum {n: 3, x: 2.5e0, flag: TRUE, tag: 'gamma'}),
             (v4:Datum {n: 4, x: 3.5e0, flag: FALSE, tag: 'delta'})
      """
    When executing query:
      """
      MATCH (v:Datum)
      WHERE v.n = 3
      RETURN FLOOR(v.x) AS down, CEIL(v.x) AS up, ABS(-v.x) AS magnitude
      """
    Then the result should be, in order:
      | down | up  | magnitude |
      | 2.0  | 3.0 | 2.5       |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gf01/power-square-root-modulus (ISO subclauses 20.22)
  @GF01 @clause-20.22
  Scenario: [optional/gf01/power-square-root-modulus] POWER, SQRT and MOD are numeric value functions
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN POWER(2, 3) AS p, SQRT(16) AS r, MOD(7, 3) AS m, EXP(0) AS e
      """
    Then the result should be, in order:
      | p   | r   | m | e   |
      | 8.0 | 4.0 | 1 | 1.0 |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gf02/trigonometric-functions (ISO subclauses 20.22)
  @GF02 @clause-20.22
  Scenario: [optional/gf02/trigonometric-functions] SIN and COS are trigonometric functions of a numeric expression
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN SIN(0) AS s, COS(0) AS c
      """
    Then the result should be, in order:
      | s   | c   |
      | 0.0 | 1.0 |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gf03/logarithmic-functions (ISO subclauses 20.22)
  @GF03 @clause-20.22
  Scenario: [optional/gf03/logarithmic-functions] LN, LOG10 and LOG compute logarithms
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN LN(1) AS n, LOG10(100) AS c, LOG(2, 8) AS g
      """
    Then the result should be, in order:
      | n   | c   | g   |
      | 0.0 | 2.0 | 3.0 |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gf06/explicit-trim (ISO subclauses 20.24)
  @GF06 @clause-20.24
  Scenario: [optional/gf06/explicit-trim] The explicit TRIM form names what to trim and from which end
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN TRIM(LEADING 'x' FROM 'xxay') AS v
      """
    Then the result should be, in order:
      | v    |
      | 'ay' |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gf05/multi-character-trim (ISO subclauses 20.24)
  @GF05 @clause-20.24
  Scenario: [optional/gf05/multi-character-trim] BTRIM, LTRIM and RTRIM trim a set of characters
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN LTRIM('xxay', 'x') AS l, RTRIM('xxay', 'y') AS r
      """
    Then the result should be, in order:
      | l    | r     |
      | 'ay' | 'xxa' |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gf10/collect-list (ISO subclauses 20.9)
  @GF10 @GF12 @clause-20.9
  Scenario: [optional/gf10/collect-list] COLLECT_LIST aggregates a column into one list value
    Given an empty graph
    And having executed:
      """
      INSERT (v1:Datum {n: 1, x: 0.5e0, flag: TRUE, tag: 'alpha'}),
             (v2:Datum {n: 2, x: 1.5e0, flag: FALSE, tag: 'beta'}),
             (v3:Datum {n: 3, x: 2.5e0, flag: TRUE, tag: 'gamma'}),
             (v4:Datum {n: 4, x: 3.5e0, flag: FALSE, tag: 'delta'})
      """
    When executing query:
      """
      MATCH (v:Datum)
      RETURN CARDINALITY(COLLECT_LIST(v.n)) AS n
      """
    Then the result should be, in order:
      | n |
      | 4 |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gf11/percentile-disc (ISO subclauses 20.9)
  @GF11 @clause-20.9
  Scenario: [optional/gf11/percentile-disc] PERCENTILE_DISC is a binary set function over a column and a fraction
    Given an empty graph
    And having executed:
      """
      INSERT (v1:Datum {n: 1, x: 0.5e0, flag: TRUE, tag: 'alpha'}),
             (v2:Datum {n: 2, x: 1.5e0, flag: FALSE, tag: 'beta'}),
             (v3:Datum {n: 3, x: 2.5e0, flag: TRUE, tag: 'gamma'}),
             (v4:Datum {n: 4, x: 3.5e0, flag: FALSE, tag: 'delta'})
      """
    When executing query:
      """
      MATCH (v:Datum)
      RETURN PERCENTILE_DISC(v.n, 1) AS p
      """
    Then the result should be, in order:
      | p |
      | 4 |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gv50/list-value-constructor (ISO subclauses 20.17, 21.2)
  @GV50 @clause-20.17 @clause-21.2
  Scenario: [optional/gv50/list-value-constructor] A list value constructor builds a list from an enumeration
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN [1, 2, 3] AS v
      """
    Then the result should be, in order:
      | v         |
      | [1, 2, 3] |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gv50/list-of-a-value-and-a-null (ISO subclauses 20.17, 22.18)
  @GV50 @clause-20.17
  Scenario: [optional/gv50/list-of-a-value-and-a-null] A list holding a value and a null keeps both of them as written
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN [1, NULL] AS v
      """
    Then the result should be, in order:
      | v         |
      | [1, null] |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gf12/cardinality-of-list-property (ISO subclauses 20.22)
  @GF12 @GV50 @clause-20.22
  Scenario: [optional/gf12/cardinality-of-list-property] CARDINALITY counts the elements of a stored list
    Given an empty graph
    And having executed:
      """
      INSERT (l1:Bag {xs: [1, 2, 3], name: 'bag'})
      """
    When executing query:
      """
      MATCH (b:Bag)
      RETURN CARDINALITY(b.xs) AS n
      """
    Then the result should be, in order:
      | n |
      | 3 |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gf13/size-of-list-property (ISO subclauses 20.22)
  @GF13 @GV50 @clause-20.15 @clause-20.22
  Scenario: [optional/gf13/size-of-list-property] SIZE is the list-only spelling of the same count
    Given an empty graph
    And having executed:
      """
      INSERT (l1:Bag {xs: [1, 2, 3], name: 'bag'})
      """
    When executing query:
      """
      MATCH (b:Bag)
      RETURN SIZE(b.xs) AS n
      """
    Then the result should be, in order:
      | n |
      | 3 |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gf20/aggregate-in-a-sort-key (ISO subclauses 16.17, 20.9)
  @GF20 @clause-16.17 @clause-20.9
  Scenario: [optional/gf20/aggregate-in-a-sort-key] A sort key may be an aggregate the projection does not return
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
      MATCH (p:Person)-[:KNOWS]->(f:Person)
      RETURN p.name AS name
      ORDER BY count(f) DESC, name
      """
    Then the result should be, in order:
      | name    |
      | 'Alice' |
      | 'Bob'   |
      | 'Carol' |
      | 'Dave'  |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gv39/date-literal-comparison (ISO subclauses 21.2, 4.16.6.2)
  @GV39 @clause-21.2
  Scenario: [optional/gv39/date-literal-comparison] A date literal compares equal to a stored date
    Given an empty graph
    And having executed:
      """
      INSERT (d1:Event {name: 'launch', happened: DATE '2024-01-15', takes: DURATION 'P2D'})
      """
    When executing query:
      """
      MATCH (e:Event)
      WHERE e.happened = DATE '2024-01-15'
      RETURN e.name AS name
      """
    Then the result should be, in any order:
      | name     |
      | 'launch' |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gv41/duration-literal-comparison (ISO subclauses 21.2, 4.16.6.3)
  @GV41 @clause-21.2
  Scenario: [optional/gv41/duration-literal-comparison] A duration literal compares equal to a stored duration
    Given an empty graph
    And having executed:
      """
      INSERT (d1:Event {name: 'launch', happened: DATE '2024-01-15', takes: DURATION 'P2D'})
      """
    When executing query:
      """
      MATCH (e:Event)
      WHERE e.takes = DURATION 'P2D'
      RETURN e.name AS name
      """
    Then the result should be, in any order:
      | name     |
      | 'launch' |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gv45/record-value (ISO subclauses 20.18, 20.19, 21.2)
  @GV45 @clause-20.18 @clause-20.19 @clause-21.2
  Scenario: [optional/gv45/record-value] A record value is a brace, a list of fields and a closing brace
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN {a: 1, b: 'x'} AS r
      """
    Then the result should be, in order:
      | r              |
      | {a: 1, b: 'x'} |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gv45/record-field-read (ISO subclauses 20.11, 20.18)
  @GV45 @clause-20.11 @clause-20.18
  Scenario: [optional/gv45/record-field-read] A field of a record is read with the period a property is read with
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN {a: 1, b: 'x'}.a AS v
      """
    Then the result should be, in order:
      | v |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gl09/float-number-suffix (ISO subclauses 21.2, 4.16.5.5)
  @GL09 @clause-21.2
  Scenario: [optional/gl09/float-number-suffix] An F suffix writes a literal as single precision
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN 1.5F AS v
      """
    Then the result should be, in order:
      | v   |
      | 1.5 |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gl10/double-number-suffix (ISO subclauses 21.2, 4.16.5.5)
  @GL10 @clause-21.2
  Scenario: [optional/gl10/double-number-suffix] A D suffix writes a literal as double precision
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN 1.5D AS v
      """
    Then the result should be, in order:
      | v   |
      | 1.5 |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gl12/sql-interval-year-to-month (ISO subclauses 21.2)
  @GL12 @clause-21.2
  Scenario: [optional/gl12/sql-interval-year-to-month] A duration written the SQL way, with a qualifier saying which fields it holds
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN INTERVAL '1-2' YEAR TO MONTH = DURATION 'P1Y2M' AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gl12/sql-interval-day-to-second (ISO subclauses 21.2)
  @GL12 @clause-21.2
  Scenario: [optional/gl12/sql-interval-day-to-second] The day and time half of the same spelling, written as SQL writes it
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN INTERVAL '3 04:05:06' DAY TO SECOND = DURATION 'P3DT4H5M6S' AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gl12/sql-datetime-literal (ISO subclauses 21.2)
  @GL12 @clause-21.2
  Scenario: [optional/gl12/sql-datetime-literal] A datetime written with a space where ISO 8601 writes a T
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN TIMESTAMP '2024-01-15 10:00:00+00:00' = ZONED DATETIME '2024-01-15T10:00:00Z' AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/ga04/comparing-values-of-different-types (ISO subclauses 22.20, 19.3)
  @GA04 @clause-19.3
  Scenario: [optional/ga04/comparing-values-of-different-types] Universal comparison orders values that are not of one type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN 1 < 'a' AS v
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/ge06/path-value-construction (ISO subclauses 20.14, 4.11.2)
  @GE06 @clause-20.14
  Scenario: [optional/ge06/path-value-construction] PATH builds a path value out of nodes and edges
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
      MATCH p = (a:Step)-[e:LINK]->(b:Step)
      WHERE a.step = 0
      RETURN PATH [a, e, b] = p AS alike
      """
    Then the result should be, in order:
      | alike |
      | true  |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/ga09/comparing-two-paths (ISO subclauses 22.13, 4.11.2)
  @GA09 @clause-19.3
  Scenario: [optional/ga09/comparing-two-paths] Two paths over the same elements compare equal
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
      MATCH p = (a:Step)-[:LINK]->(b:Step), q = (c:Step)-[:LINK]->(d:Step)
      WHERE a.step = 0 AND c.step = 0
      RETURN p = q AS alike
      """
    Then the result should be, in order:
      | alike |
      | true  |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gf04/path-length-function (ISO subclauses 20.13, 4.11.2)
  @GF04
  Scenario: [optional/gf04/path-length-function] PATH_LENGTH counts the edges of a path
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
      MATCH p = (a:Step)-[:LINK]->(b:Step)
      WHERE a.step = 0
      RETURN PATH_LENGTH(p) AS len
      """
    Then the result should be, in order:
      | len |
      | 1   |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/g004/path-value-concatenation (ISO subclauses 20.13, 4.11.2)
  @G004
  Scenario: [optional/g004/path-value-concatenation] Two paths that meet at a node concatenate into one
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
      MATCH p = (a:Step)-[:LINK]->(b:Step), q = (b)-[:LINK]->(c:Step)
      WHERE a.step = 0
      RETURN PATH_LENGTH(p || q) AS len
      """
    Then the result should be, in order:
      | len |
      | 2   |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gf04/elements-function (ISO subclauses 20.16, 4.11.2)
  @GF04 @clause-20.16
  Scenario: [optional/gf04/elements-function] ELEMENTS answers the nodes and edges of a path as a list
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
      MATCH p = (a:Step)-[:LINK]->(b:Step)
      WHERE a.step = 0
      RETURN SIZE(ELEMENTS(p)) AS n
      """
    Then the result should be, in order:
      | n |
      | 3 |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gf07/byte-string-trim (ISO subclauses 20.25, 4.16.4)
  @GF07 @clause-20.25
  Scenario: [optional/gf07/byte-string-trim] TRIM removes leading and trailing bytes from a byte string
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN OCTET_LENGTH(TRIM(BOTH X'00' FROM X'00AB00')) AS n
      """
    Then the result should be, in order:
      | n |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gv35/byte-length (ISO subclauses 20.22, 4.16.4)
  @GV35 @clause-20.22
  Scenario: [optional/gv35/byte-length] BYTE_LENGTH and OCTET_LENGTH both count the bytes of a byte string
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN BYTE_LENGTH(X'00AB00') = OCTET_LENGTH(X'00AB00') AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gv35/byte-string-concatenation (ISO subclauses 20.25, 4.16.4)
  @GV35 @clause-20.25
  Scenario: [optional/gv35/byte-string-concatenation] The concatenation operator joins two byte strings
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN OCTET_LENGTH(X'0102' || X'0304') = 4 AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gv35/byte-string-substring (ISO subclauses 20.25, 4.16.4)
  @GV35 @clause-20.25
  Scenario: [optional/gv35/byte-string-substring] LEFT and RIGHT take bytes off the ends of a byte string
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN OCTET_LENGTH(LEFT(X'01020304', 2)) + OCTET_LENGTH(RIGHT(X'01020304', 2)) = 4 AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/gv50/trim-list-function (ISO subclauses 20.16)
  @GV50 @clause-20.16
  Scenario: [optional/gv50/trim-list-function] TRIM over a list and a number is a list value function
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN TRIM([1, 2, 3], 2) AS v
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/ge05/binding-table-parameter (ISO subclauses 11.2, 17.7, 19.6)
  @GE05 @clause-11.2 @clause-17.7 @clause-19.6
  Scenario: [optional/ge05/binding-table-parameter] A binding table passed in as a parameter is a binding table
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    And parameters are:
      | t | TABLE {columns: ['id'], rows: [[1], [2]]} |
    When executing query:
      """
      RETURN $$t IS TYPED BINDING TABLE AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/ge01/graph-value-written-with-graph (ISO subclauses 20.1, 20.2, 19.6)
  @GE01 @clause-19.6 @clause-20.1 @clause-20.2
  Scenario: [optional/ge01/graph-value-written-with-graph] A graph is a value, and the graph the query reads is one
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN ((PROPERTY GRAPH CURRENT_PROPERTY_GRAPH) IS TYPED ANY PROPERTY GRAPH) AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/ge02/binding-table-value-from-a-subquery (ISO subclauses 20.1, 11.2)
  @GE02 @clause-11.2 @clause-20.1
  Scenario: [optional/ge02/binding-table-value-from-a-subquery] A subquery written as a binding table value has rows to count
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
      RETURN CARDINALITY(BINDING TABLE { MATCH (p:Person) RETURN p.name AS name }) AS n
      """
    Then the result should be, in order:
      | n |
      | 5 |

  # gql-compat @ 9de1991, corpus/suite/22-optional-value.yaml, case optional/ge02/binding-table-reference-value-expression (ISO subclauses 11.2, 17.4, 17.7)
  @GE02 @GE05 @clause-11.2 @clause-17.4 @clause-17.7
  Scenario: [optional/ge02/binding-table-reference-value-expression] A binding table reference is a value, and one table equals itself
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    And parameters are:
      | t | TABLE {columns: ['id'], rows: [[1], [2]]} |
    When executing query:
      """
      RETURN $$t = $$t AS v
      """
    Then the result should be, in order:
      | v    |
      | true |
