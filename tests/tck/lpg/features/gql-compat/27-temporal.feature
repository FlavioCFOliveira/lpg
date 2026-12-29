# Translated from gql-compat @ 9de1991 (https://github.com/tamnd/gql-compat),
# corpus/suite/27-temporal.yaml, licensed Apache-2.0 (LICENSE-gql-compat in this
# directory; gql-compat states no copyright notice and has no NOTICE file).
# Changed: the cases are rewritten as scenarios of lpg's conformance runner,
# with their fixtures as INSERT statements, by
# docs/evidence/lab-sprint-3/gqlcompat_translate.py. Do not edit by hand.

Feature: gql-compat 27-temporal

  # gql-compat @ 9de1991, corpus/suite/27-temporal.yaml, case optional/gv40/zoned-datetime-function-from-a-string (ISO subclauses 20.27, 4.16.6.2)
  @GV40 @clause-20.27
  Scenario: [optional/gv40/zoned-datetime-function-from-a-string] ZONED_DATETIME reads a string as a zoned datetime
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN ZONED_DATETIME('2024-01-15T10:00:00Z') = ZONED DATETIME '2024-01-15T10:00:00Z' AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/27-temporal.yaml, case optional/gv39/local-datetime-function-from-a-string (ISO subclauses 20.27, 4.16.6.2)
  @GV39 @clause-20.27
  Scenario: [optional/gv39/local-datetime-function-from-a-string] LOCAL_DATETIME reads a string as a local datetime
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN LOCAL_DATETIME('2024-01-15T10:00:00') = LOCAL DATETIME '2024-01-15T10:00:00' AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/27-temporal.yaml, case optional/gv40/zoned-time-function-from-a-string (ISO subclauses 20.27, 4.16.6.2)
  @GV40 @clause-20.27
  Scenario: [optional/gv40/zoned-time-function-from-a-string] ZONED_TIME reads a string as a zoned time
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN ZONED_TIME('10:00:00Z') = ZONED TIME '10:00:00Z' AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/27-temporal.yaml, case optional/gv39/local-time-function-from-a-record (ISO subclauses 20.27, 20.18, 20.19, 4.16.6.2)
  @GV39 @clause-20.18 @clause-20.19 @clause-20.27
  Scenario: [optional/gv39/local-time-function-from-a-record] LOCAL_TIME reads a record of fields as a local time
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN LOCAL_TIME({hour: 10, minute: 30}) = LOCAL TIME '10:30:00' AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/27-temporal.yaml, case optional/gv40/current-timestamp-reads-the-clock (ISO subclauses 20.27, 4.16.6.2)
  @GV40 @clause-20.27
  Scenario: [optional/gv40/current-timestamp-reads-the-clock] CURRENT_TIMESTAMP is the session clock as a zoned datetime
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CURRENT_TIMESTAMP > ZONED DATETIME '2024-01-01T00:00:00Z' AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/27-temporal.yaml, case optional/gv40/current-time-reads-the-clock (ISO subclauses 20.27, 4.16.6.2)
  @GV40 @clause-20.27
  Scenario: [optional/gv40/current-time-reads-the-clock] CURRENT_TIME is the session clock as a zoned time
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN CURRENT_TIME >= ZONED TIME '00:00:00Z' AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/27-temporal.yaml, case optional/gv39/local-timestamp-reads-the-clock (ISO subclauses 20.27, 4.16.6.2)
  @GV39 @clause-20.27
  Scenario: [optional/gv39/local-timestamp-reads-the-clock] LOCAL_TIMESTAMP is the session clock with no time zone
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN LOCAL_TIMESTAMP > LOCAL DATETIME '2024-01-01T00:00:00' AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/27-temporal.yaml, case optional/gv39/local-time-reads-the-clock (ISO subclauses 20.27, 4.16.6.2)
  @GV39 @clause-20.27
  Scenario: [optional/gv39/local-time-reads-the-clock] LOCAL_TIME may be written with no parentheses at all
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN LOCAL_TIME >= LOCAL TIME '00:00:00' AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/27-temporal.yaml, case optional/gv40/time-literal (ISO subclauses 21.2, 4.16.6.2)
  @GV40 @clause-21.2
  Scenario: [optional/gv40/time-literal] TIME and a string is a literal of the zoned time type
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN TIME '10:00:00Z' = ZONED TIME '10:00:00Z' AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/27-temporal.yaml, case optional/gv41/duration-added-to-a-duration (ISO subclauses 20.28, 4.16.6.4)
  @GV41 @clause-20.28
  Scenario: [optional/gv41/duration-added-to-a-duration] Two durations add
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN DURATION 'P1D' + DURATION 'PT1H' = DURATION 'P1DT1H' AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/27-temporal.yaml, case optional/gv41/duration-subtracted-from-a-duration (ISO subclauses 20.28, 4.16.6.4)
  @GV41 @clause-20.28
  Scenario: [optional/gv41/duration-subtracted-from-a-duration] One duration subtracts from another
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN DURATION 'P3D' - DURATION 'P1D' = DURATION 'P2D' AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/27-temporal.yaml, case optional/gv41/duration-multiplied-by-a-number (ISO subclauses 20.28, 4.16.6.4)
  @GV41 @clause-20.28
  Scenario: [optional/gv41/duration-multiplied-by-a-number] A duration times a number is a longer duration
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN DURATION 'P1D' * 3 = DURATION 'P3D' AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/27-temporal.yaml, case optional/gv41/number-multiplied-by-a-duration (ISO subclauses 20.28, 4.16.6.4)
  @GV41 @clause-20.28
  Scenario: [optional/gv41/number-multiplied-by-a-duration] The number may be written on the left of the multiplication
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN 3 * DURATION 'P1D' = DURATION 'P3D' AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/27-temporal.yaml, case optional/gv41/duration-divided-by-a-number (ISO subclauses 20.28, 4.16.6.4)
  @GV41 @clause-20.28
  Scenario: [optional/gv41/duration-divided-by-a-number] A duration divided by a number is a shorter duration
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN DURATION 'P3D' / 3 = DURATION 'P1D' AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/27-temporal.yaml, case optional/gv41/negated-duration (ISO subclauses 20.28, 4.16.6.4)
  @GV41 @clause-20.28
  Scenario: [optional/gv41/negated-duration] A minus sign in front of a duration negates it
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN -DURATION 'P1D' = DURATION 'P1D' * -1 AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/27-temporal.yaml, case optional/gv41/duration-between-two-dates (ISO subclauses 20.28, 4.16.6.4)
  @GV41 @clause-20.28
  Scenario: [optional/gv41/duration-between-two-dates] DURATION_BETWEEN is the difference of two datetimes
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN DURATION_BETWEEN(DATE '2024-01-15', DATE '2024-01-20') = DURATION 'P5D' AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/27-temporal.yaml, case optional/gv41/duration-between-under-a-qualifier (ISO subclauses 20.28, 4.16.6.3, 4.16.6.4)
  @GV41 @clause-20.28
  Scenario: [optional/gv41/duration-between-under-a-qualifier] A qualifier says which fields DURATION_BETWEEN answers in
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN DURATION_BETWEEN(DATE '2024-01-15', DATE '2024-03-20') YEAR TO MONTH = DURATION 'P2M' AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/27-temporal.yaml, case optional/gv41/absolute-value-of-a-duration (ISO subclauses 20.29, 4.16.6.4)
  @GV41 @clause-20.29
  Scenario: [optional/gv41/absolute-value-of-a-duration] ABS of a negative duration is the positive one
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN ABS(DURATION 'P1D' * -1) = DURATION 'P1D' AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/27-temporal.yaml, case optional/gv41/duration-function-from-a-record (ISO subclauses 20.29, 20.18, 4.16.6.3)
  @GV41 @clause-20.18 @clause-20.29
  Scenario: [optional/gv41/duration-function-from-a-record] DURATION reads a record of fields as a duration
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN DURATION({day: 3, hour: 4, minute: 5, second: 6.5}) = DURATION 'P3DT4H5M6.5S' AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/27-temporal.yaml, case optional/gv39/datetime-plus-a-duration (ISO subclauses 20.26, 4.16.6.4)
  @GV39 @clause-20.26
  Scenario: [optional/gv39/datetime-plus-a-duration] A duration added to a datetime is a later datetime
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN LOCAL DATETIME '2024-01-15T10:00:00' + DURATION 'PT1H' = LOCAL DATETIME '2024-01-15T11:00:00' AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/27-temporal.yaml, case optional/gv39/duration-plus-a-datetime (ISO subclauses 20.26, 4.16.6.4)
  @GV39 @clause-20.26 @clause-20.28
  Scenario: [optional/gv39/duration-plus-a-datetime] The duration may be written on the left of the addition
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN DURATION 'P1D' + DATE '2024-01-15' = DATE '2024-01-16' AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/27-temporal.yaml, case optional/gv41/duration-string-with-years-and-months (ISO subclauses 21.2, 4.16.6.3)
  @GV41 @clause-21.2
  Scenario: [optional/gv41/duration-string-with-years-and-months] A duration string may hold years and months
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN DURATION 'P1Y2M' = DURATION({year: 1, month: 2}) AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/27-temporal.yaml, case optional/gv41/duration-string-with-days-and-time (ISO subclauses 21.2, 4.16.6.3)
  @GV41 @clause-21.2
  Scenario: [optional/gv41/duration-string-with-days-and-time] A duration string may hold days and a time of day
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN DURATION 'P3DT4H5M6.5S' = DURATION({day: 3, hour: 4, minute: 5, second: 6.5}) AS v
      """
    Then the result should be, in order:
      | v    |
      | true |

  # gql-compat @ 9de1991, corpus/suite/27-temporal.yaml, case optional/gv41/duration-string-with-a-negative-field (ISO subclauses 21.2, 4.16.6.3)
  @GV41 @clause-21.2
  Scenario: [optional/gv41/duration-string-with-a-negative-field] A field of a duration string may carry its own minus sign
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN DURATION 'P-1D' = DURATION 'P1D' * -1 AS v
      """
    Then the result should be, in order:
      | v    |
      | true |
