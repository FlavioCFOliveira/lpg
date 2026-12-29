# Translated from gql-compat @ 9de1991 (https://github.com/tamnd/gql-compat),
# corpus/suite/25-value-types.yaml, licensed Apache-2.0 (LICENSE-gql-compat in this
# directory; gql-compat states no copyright notice and has no NOTICE file).
# Changed: the cases are rewritten as scenarios of lpg's conformance runner,
# with their fixtures as INSERT statements, by
# docs/evidence/lab-sprint-3/gqlcompat_translate.py. Do not edit by hand.

Feature: gql-compat 25-value-types

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv02/int8 (ISO subclauses 4.16.1, 4.16.5.1, 4.16.5.3, 18.9, 20.8)
  @GV02 @clause-18.9 @clause-20.8
  Scenario: [optional/gv02/int8] INT8 is the 8 bit signed integer type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(127 AS INT8) AS v
      """
    Then the result should be, in order:
      | v   |
      | 127 |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv04/int16 (ISO subclauses 4.16.5.3, 18.9, 20.8)
  @GV04 @clause-18.9 @clause-20.8
  Scenario: [optional/gv04/int16] INT16 is the 16 bit signed integer type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(32767 AS INT16) AS v
      """
    Then the result should be, in order:
      | v     |
      | 32767 |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv07/int32 (ISO subclauses 4.16.5.3, 18.9, 20.8)
  @GV07 @clause-18.9 @clause-20.8
  Scenario: [optional/gv07/int32] INT32 is the 32 bit signed integer type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(2147483647 AS INT32) AS v
      """
    Then the result should be, in order:
      | v          |
      | 2147483647 |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv12/int64 (ISO subclauses 4.16.5.3, 18.9, 20.8)
  @GV12 @clause-18.9 @clause-20.8
  Scenario: [optional/gv12/int64] INT64 is the 64 bit signed integer type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(9223372036854775807 AS INT64) AS v
      """
    Then the result should be, in order:
      | v                   |
      | 9223372036854775807 |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv14/int128 (ISO subclauses 4.16.5.3, 18.9, 20.8)
  @GV14 @clause-18.9 @clause-20.8
  Scenario: [optional/gv14/int128] INT128 is the 128 bit signed integer type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(1 AS INT128) AS v
      """
    Then the result should be, in order:
      | v |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv16/int256 (ISO subclauses 4.16.5.3, 18.9, 20.8)
  @GV16 @clause-18.9 @clause-20.8
  Scenario: [optional/gv16/int256] INT256 is the 256 bit signed integer type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(1 AS INT256) AS v
      """
    Then the result should be, in order:
      | v |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv18/smallint (ISO subclauses 4.16.5.3, 18.9, 20.8)
  @GV18 @clause-18.9 @clause-20.8
  Scenario: [optional/gv18/smallint] SMALLINT is the small signed integer type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(1 AS SMALLINT) AS v
      """
    Then the result should be, in order:
      | v |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv19/bigint (ISO subclauses 4.16.5.3, 18.9, 20.8)
  @GV19 @clause-18.9 @clause-20.8
  Scenario: [optional/gv19/bigint] BIGINT is the big signed integer type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(1 AS BIGINT) AS v
      """
    Then the result should be, in order:
      | v |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv09/specified-integer-precision (ISO subclauses 4.16.5.2, 4.16.5.3, 18.9, 20.8)
  @GV09 @clause-18.9 @clause-20.8
  Scenario: [optional/gv09/specified-integer-precision] A signed integer type may name its precision
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(123456789 AS INT(9)) AS v
      """
    Then the result should be, in order:
      | v         |
      | 123456789 |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv01/uint8 (ISO subclauses 4.16.5.3, 18.9, 20.8)
  @GV01 @clause-18.9 @clause-20.8
  Scenario: [optional/gv01/uint8] UINT8 is the 8 bit unsigned integer type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(255 AS UINT8) AS v
      """
    Then the result should be, in order:
      | v   |
      | 255 |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv03/uint16 (ISO subclauses 4.16.5.3, 18.9, 20.8)
  @GV03 @clause-18.9 @clause-20.8
  Scenario: [optional/gv03/uint16] UINT16 is the 16 bit unsigned integer type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(65535 AS UINT16) AS v
      """
    Then the result should be, in order:
      | v     |
      | 65535 |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv06/uint32 (ISO subclauses 4.16.5.3, 18.9, 20.8)
  @GV06 @clause-18.9 @clause-20.8
  Scenario: [optional/gv06/uint32] UINT32 is the 32 bit unsigned integer type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(4294967295 AS UINT32) AS v
      """
    Then the result should be, in order:
      | v          |
      | 4294967295 |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv11/uint64 (ISO subclauses 4.16.5.3, 18.9, 20.8)
  @GV11 @clause-18.9 @clause-20.8
  Scenario: [optional/gv11/uint64] UINT64 is the 64 bit unsigned integer type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(4294967296 AS UINT64) AS v
      """
    Then the result should be, in order:
      | v          |
      | 4294967296 |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv13/uint128 (ISO subclauses 4.16.5.3, 18.9, 20.8)
  @GV13 @clause-18.9 @clause-20.8
  Scenario: [optional/gv13/uint128] UINT128 is the 128 bit unsigned integer type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(1 AS UINT128) AS v
      """
    Then the result should be, in order:
      | v |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv15/uint256 (ISO subclauses 4.16.5.3, 18.9, 20.8)
  @GV15 @clause-18.9 @clause-20.8
  Scenario: [optional/gv15/uint256] UINT256 is the 256 bit unsigned integer type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(1 AS UINT256) AS v
      """
    Then the result should be, in order:
      | v |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv05/usmallint (ISO subclauses 4.16.5.3, 18.9, 20.8)
  @GV05 @clause-18.9 @clause-20.8
  Scenario: [optional/gv05/usmallint] USMALLINT is the small unsigned integer type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(1 AS USMALLINT) AS v
      """
    Then the result should be, in order:
      | v |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv08/uint (ISO subclauses 4.16.5.3, 18.9, 20.8)
  @GV08 @clause-18.9 @clause-20.8
  Scenario: [optional/gv08/uint] UINT is the regular unsigned integer type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(1 AS UINT) AS v
      """
    Then the result should be, in order:
      | v |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv10/ubigint (ISO subclauses 4.16.5.3, 18.9, 20.8)
  @GV10 @clause-18.9 @clause-20.8
  Scenario: [optional/gv10/ubigint] UBIGINT is the big unsigned integer type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(1 AS UBIGINT) AS v
      """
    Then the result should be, in order:
      | v |
      | 1 |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv17/decimal (ISO subclauses 4.16.5.4, 18.9, 20.8)
  @GV17 @clause-18.9 @clause-20.8
  Scenario: [optional/gv17/decimal] DECIMAL is an exact number with a precision and a scale
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST('1.20' AS DECIMAL(5, 2)) AS v
      """
    Then the result should be, in order:
      | v   |
      | 1.2 |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv20/float16 (ISO subclauses 4.16.5.5, 18.9, 20.8)
  @GV20 @clause-18.9 @clause-20.8
  Scenario: [optional/gv20/float16] FLOAT16 is the 16 bit floating point type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(0.5 AS FLOAT16) AS v
      """
    Then the result should be, in order:
      | v   |
      | 0.5 |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv21/float32 (ISO subclauses 4.16.5.5, 18.9, 20.8)
  @GV21 @clause-18.9 @clause-20.8
  Scenario: [optional/gv21/float32] FLOAT32 is the 32 bit floating point type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(0.5 AS FLOAT32) AS v
      """
    Then the result should be, in order:
      | v   |
      | 0.5 |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv24/float64 (ISO subclauses 4.16.5.5, 18.9, 20.8)
  @GV24 @clause-18.9 @clause-20.8
  Scenario: [optional/gv24/float64] FLOAT64 is the 64 bit floating point type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(0.5 AS FLOAT64) AS v
      """
    Then the result should be, in order:
      | v   |
      | 0.5 |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv25/float128 (ISO subclauses 4.16.5.5, 18.9, 20.8)
  @GV25 @clause-18.9 @clause-20.8
  Scenario: [optional/gv25/float128] FLOAT128 is the 128 bit floating point type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(0.5 AS FLOAT128) AS v
      """
    Then the result should be, in order:
      | v   |
      | 0.5 |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv26/float256 (ISO subclauses 4.16.5.5, 18.9, 20.8)
  @GV26 @clause-18.9 @clause-20.8
  Scenario: [optional/gv26/float256] FLOAT256 is the 256 bit floating point type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(0.5 AS FLOAT256) AS v
      """
    Then the result should be, in order:
      | v   |
      | 0.5 |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv22/specified-float-precision (ISO subclauses 4.16.5.5, 18.9, 20.8)
  @GV22 @clause-18.9 @clause-20.8
  Scenario: [optional/gv22/specified-float-precision] A floating point type may name its precision
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(0.5 AS FLOAT(10)) AS v
      """
    Then the result should be, in order:
      | v   |
      | 0.5 |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv23/float-synonyms (ISO subclauses 4.12.4, 4.16.5.5, 18.9, 20.8)
  @GV23 @clause-18.9 @clause-20.8
  Scenario: [optional/gv23/float-synonyms] REAL and DOUBLE PRECISION are floating point type names
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST(0.5 AS REAL) AS a, CAST(0.5 AS DOUBLE PRECISION) AS b
      """
    Then the result should be, in order:
      | a   | b   |
      | 0.5 | 0.5 |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv31/string-maximum-length (ISO subclauses 4.16.3.1, 18.9, 20.8)
  @GV31 @clause-18.9 @clause-20.8
  Scenario: [optional/gv31/string-maximum-length] A character string type may name a maximum length
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST('abc' AS STRING(10)) AS v
      """
    Then the result should be, in order:
      | v     |
      | 'abc' |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv30/string-minimum-length (ISO subclauses 4.16.3.1, 18.9, 20.8)
  @GV30 @clause-18.9 @clause-20.8
  Scenario: [optional/gv30/string-minimum-length] A character string type may name a minimum and a maximum length
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST('abc' AS STRING(2, 10)) AS v
      """
    Then the result should be, in order:
      | v     |
      | 'abc' |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv32/string-fixed-length (ISO subclauses 4.16.3.1, 18.9, 20.8)
  @GV32 @clause-18.9 @clause-20.8
  Scenario: [optional/gv32/string-fixed-length] CHAR is the fixed length character string type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CAST('a' AS CHAR(3)) AS v
      """
    Then the result should be, in order:
      | v     |
      | 'a  ' |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv35/byte-string (ISO subclauses 4.16.4, 18.9, 19.6)
  @GV35 @clause-18.9 @clause-19.6
  Scenario: [optional/gv35/byte-string] BYTES is the byte string type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN (X'01AF' IS TYPED BYTES) AS v, (1 IS TYPED BYTES) AS w
      """
    Then the result should be, in order:
      | v    | w     |
      | true | false |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv37/byte-string-maximum-length (ISO subclauses 4.16.4, 18.9, 19.6)
  @GV37 @clause-18.9 @clause-19.6
  Scenario: [optional/gv37/byte-string-maximum-length] A byte string type may name a maximum length
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN (X'01AF' IS TYPED BYTES(10)) AS v, (X'01AF' IS TYPED BYTES(1)) AS w
      """
    Then the result should be, in order:
      | v    | w     |
      | true | false |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv36/byte-string-minimum-length (ISO subclauses 4.16.4, 18.9, 19.6)
  @GV36 @clause-18.9 @clause-19.6
  Scenario: [optional/gv36/byte-string-minimum-length] A byte string type may name a minimum and a maximum length
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN (X'01AF' IS TYPED BYTES(2, 10)) AS v, (X'01AF' IS TYPED BYTES(3, 10)) AS w
      """
    Then the result should be, in order:
      | v    | w     |
      | true | false |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv38/byte-string-fixed-length (ISO subclauses 4.16.4, 18.9, 19.6)
  @GV38 @clause-18.9 @clause-19.6
  Scenario: [optional/gv38/byte-string-fixed-length] BINARY is the fixed length byte string type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN (X'01AF03FF' IS TYPED BINARY(4)) AS v, (X'01AF' IS TYPED BINARY(4)) AS w
      """
    Then the result should be, in order:
      | v    | w     |
      | true | false |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv40/zoned-temporal-types (ISO subclauses 4.16.6.1, 18.9, 19.6)
  @GV40 @clause-18.9 @clause-19.6
  Scenario: [optional/gv40/zoned-temporal-types] ZONED DATETIME and ZONED TIME are the temporal types that carry a zone
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN (1 IS TYPED ZONED DATETIME) AS a, (1 IS TYPED ZONED TIME) AS b
      """
    Then the result should be, in order:
      | a     | b     |
      | false | false |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv55/path-value-type (ISO subclauses 4.15.1, 4.15.2, 18.9, 19.6)
  @GV55 @clause-18.9 @clause-19.6
  Scenario: [optional/gv55/path-value-type] PATH is the path value type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN (1 IS TYPED PATH) AS v
      """
    Then the result should be, in order:
      | v     |
      | false |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv45/record-type (ISO subclauses 4.12.7, 4.15.4, 18.9, 19.6)
  @GV45 @GV47 @clause-18.9 @clause-19.6
  Scenario: [optional/gv45/record-type] RECORD is the record type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN (1 IS TYPED ANY RECORD) AS v
      """
    Then the result should be, in order:
      | v     |
      | false |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv46/closed-record-type (ISO subclauses 4.12.7, 18.9, 18.10, 19.6)
  @GV46 @clause-18.9 @clause-18.10 @clause-19.6
  Scenario: [optional/gv46/closed-record-type] A record type that lists its fields is a closed record type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN (1 IS TYPED RECORD { a :: INT }) AS v
      """
    Then the result should be, in order:
      | v     |
      | false |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv48/nested-record-type (ISO subclauses 4.12.2, 18.9, 18.10, 19.6)
  @GV48 @clause-18.9 @clause-18.10 @clause-19.6
  Scenario: [optional/gv48/nested-record-type] A record type may name a record as the type of one of its fields
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN (1 IS TYPED RECORD { a :: RECORD { b :: INT } }) AS v
      """
    Then the result should be, in order:
      | v     |
      | false |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv60/graph-reference-type (ISO subclauses 4.4.4, 4.16.7, 18.9, 19.6)
  @GV60 @clause-18.9 @clause-19.6
  Scenario: [optional/gv60/graph-reference-type] ANY GRAPH is the open graph reference value type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN (1 IS TYPED ANY GRAPH) AS v
      """
    Then the result should be, in order:
      | v     |
      | false |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv61/binding-table-reference-type (ISO subclauses 4.13.3, 18.8, 18.9, 19.6)
  @GV61 @clause-18.8 @clause-18.9 @clause-19.6
  Scenario: [optional/gv61/binding-table-reference-type] BINDING TABLE is the binding table reference value type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN (1 IS TYPED BINDING TABLE) AS v
      """
    Then the result should be, in order:
      | v     |
      | false |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/ga06/node-reference-value-type (ISO subclauses 4.16.7, 18.9, 19.6)
  @GA06 @clause-18.9 @clause-19.6
  Scenario: [optional/ga06/node-reference-value-type] ANY NODE is the open node reference value type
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
      RETURN (p IS TYPED ANY NODE) AS a, (1 IS TYPED VERTEX) AS b
      """
    Then the result should be, in order:
      | a    | b     |
      | true | false |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/ga06/edge-reference-value-type (ISO subclauses 4.16.7, 18.9, 19.6)
  @GA06 @clause-18.9 @clause-19.6
  Scenario: [optional/ga06/edge-reference-value-type] ANY EDGE is the open edge reference value type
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
      MATCH (:Person)-[r:KNOWS]->(:Person)
      WHERE r.since = 2015
      RETURN (r IS TYPED ANY EDGE) AS a, (1 IS TYPED RELATIONSHIP) AS b
      """
    Then the result should be, in order:
      | a    | b     |
      | true | false |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/ga06/closed-edge-reference-value-type (ISO subclauses 4.16.7, 18.3, 18.9, 19.6)
  @GA06 @clause-18.3 @clause-18.9 @clause-19.6
  Scenario: [optional/ga06/closed-edge-reference-value-type] An edge type pattern is a closed edge reference value type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN (1 IS TYPED (:Person)-[:KNOWS]->(:Person)) AS v
      """
    Then the result should be, in order:
      | v     |
      | false |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv60/closed-graph-reference-value-type (ISO subclauses 4.16.7, 18.1, 18.9, 19.6)
  @GV60 @clause-18.1 @clause-18.9 @clause-19.6
  Scenario: [optional/gv60/closed-graph-reference-value-type] A graph type written out is a closed graph reference value type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN (1 IS TYPED PROPERTY GRAPH { (:Person) }) AS v
      """
    Then the result should be, in order:
      | v     |
      | false |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/ga06/boolean-type (ISO subclauses 4.16.2, 18.9, 19.6)
  @GA06 @clause-18.9 @clause-19.6
  Scenario: [optional/ga06/boolean-type] BOOL and BOOLEAN are the two spellings of the boolean type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN (TRUE IS TYPED BOOL) AS a, (1 IS TYPED BOOLEAN) AS b
      """
    Then the result should be, in order:
      | a    | b     |
      | true | false |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv50/list-value-type (ISO subclauses 4.15.3, 18.9, 19.6)
  @GV50 @clause-18.9 @clause-19.6
  Scenario: [optional/gv50/list-value-type] A list value type is written either with angle brackets or with the element type in front
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN ([1, 2] IS TYPED LIST<INT>) AS a,
             ([1, 2] IS TYPED INT ARRAY) AS b,
             (1 IS TYPED LIST<INT>) AS c
      """
    Then the result should be, in order:
      | a    | b    | c     |
      | true | true | false |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv66/open-dynamic-union (ISO subclauses 4.14.1, 4.14.3, 18.9, 19.6)
  @GV65 @GV66 @clause-18.9 @clause-19.6
  Scenario: [optional/gv66/open-dynamic-union] ANY VALUE is the open dynamic union type, which every value belongs to
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN (1 IS TYPED ANY VALUE) AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv67/closed-dynamic-union (ISO subclauses 4.14.3, 18.9, 19.6)
  @GV67 @clause-18.9 @clause-19.6
  Scenario: [optional/gv67/closed-dynamic-union] A list of types separated by vertical bars is a closed dynamic union type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN (1 IS TYPED INT | STRING) AS v
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv68/dynamic-property-value-type (ISO subclauses 4.14.2, 18.9, 19.6)
  @GV68 @clause-18.9 @clause-19.6
  Scenario: [optional/gv68/dynamic-property-value-type] ANY PROPERTY VALUE is the type of everything a property may hold
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN (1 IS TYPED ANY PROPERTY VALUE) AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv71/null-type (ISO subclauses 4.12.5, 4.16.8, 18.9, 19.6)
  @GV70 @GV71 @clause-18.9 @clause-19.6
  Scenario: [optional/gv71/null-type] NULL is the null type, whose only value is the null value
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN (NULL IS TYPED NULL) AS a, (1 IS TYPED NULL) AS b
      """
    Then the result should be, in order:
      | a    | b     |
      | true | false |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv72/empty-type (ISO subclauses 4.12.5, 4.16.8, 18.9, 19.6)
  @GV72 @clause-18.9 @clause-19.6
  Scenario: [optional/gv72/empty-type] NOTHING is the empty type, which no value belongs to
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN (1 IS TYPED NOTHING) AS a, (NULL IS TYPED NOTHING) AS b
      """
    Then the result should be, in order:
      | a     | b     |
      | false | false |

  # gql-compat @ 9de1991, corpus/suite/25-value-types.yaml, case optional/gv90/explicit-nullability (ISO subclauses 4.17.4, 4.17.4.1, 4.17.4.2, 18.9, 19.6)
  @GV90 @clause-18.9 @clause-19.6
  Scenario: [optional/gv90/explicit-nullability] NOT NULL on a value type makes the type material
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN (NULL IS TYPED INT NOT NULL) AS v
      """
    Then the result should be, in order:
      | v     |
      | false |
