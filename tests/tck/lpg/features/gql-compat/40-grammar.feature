# Translated from gql-compat @ 9de1991 (https://github.com/tamnd/gql-compat),
# corpus/suite/40-grammar.yaml, licensed Apache-2.0 (LICENSE-gql-compat in this
# directory; gql-compat states no copyright notice and has no NOTICE file).
# Changed: the cases are rewritten as scenarios of lpg's conformance runner,
# with their fixtures as INSERT statements, by
# docs/evidence/lab-sprint-3/gqlcompat_translate.py. Do not edit by hand.

Feature: gql-compat 40-grammar

  # gql-compat @ 9de1991, corpus/suite/40-grammar.yaml, case grammar/keywords-are-case-insensitive (ISO subclauses 21.3)
  @clause-21.3
  Scenario: [grammar/keywords-are-case-insensitive] Keywords are matched without regard to case
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      match (u:Solo) return 1 as v
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/40-grammar.yaml, case grammar/keywords-mixed-case (ISO subclauses 21.3)
  @clause-21.3
  Scenario: [grammar/keywords-mixed-case] A keyword may mix cases within itself
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      MaTcH (u:Solo) ReTuRn 1 AS v
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/40-grammar.yaml, case grammar/whitespace-between-tokens-is-free (ISO subclauses 21.3)
  @clause-21.3
  Scenario: [grammar/whitespace-between-tokens-is-free] Line breaks and runs of spaces between tokens carry no meaning
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      MATCH
          (u:Solo)

      RETURN
          1     AS     v
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/40-grammar.yaml, case grammar/comment-between-tokens (ISO subclauses 21.3)
  @clause-21.3
  Scenario: [grammar/comment-between-tokens] A comment is a separator and may appear wherever whitespace may
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      MATCH /* here */ (u:Solo) /* and here */ RETURN 1 AS v
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/40-grammar.yaml, case grammar/delimited-identifier-accent (ISO subclauses 21.3)
  @clause-21.3
  Scenario: [grammar/delimited-identifier-accent] An accent-quoted identifier may stand where the grammar writes an identifier
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      MATCH (u:`Solo`)
      RETURN 1 AS v
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/40-grammar.yaml, case grammar/delimited-identifier-double-quoted (ISO subclauses 21.3)
  @clause-21.3
  Scenario: [grammar/delimited-identifier-double-quoted] A double-quoted identifier is the other delimited form
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      MATCH (u:"Solo")
      RETURN 1 AS v
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/40-grammar.yaml, case grammar/reject-delimited-identifier-as-variable (ISO subclauses 21.3)
  @clause-21.3
  Scenario: [grammar/reject-delimited-identifier-as-variable] A variable is a regular identifier and cannot be delimited
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      MATCH (`odd name`:Solo)
      RETURN 1 AS v
      """
    Then an exception condition should be raised: 42001

  # gql-compat @ 9de1991, corpus/suite/40-grammar.yaml, case grammar/delimited-identifier-holds-a-keyword (ISO subclauses 21.3)
  @clause-21.3
  Scenario: [grammar/delimited-identifier-holds-a-keyword] Delimiting an identifier lets it be spelled like a keyword
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN 1 AS `MATCH`
      """
    Then the statement succeeds

  # gql-compat @ 9de1991, corpus/suite/40-grammar.yaml, case grammar/reject-keyword-as-bare-identifier (ISO subclauses 21.3)
  @clause-21.3
  Scenario: [grammar/reject-keyword-as-bare-identifier] A reserved word is not a regular identifier
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN 1 AS MATCH
      """
    Then an exception condition should be raised: 42001

  # gql-compat @ 9de1991, corpus/suite/40-grammar.yaml, case grammar/reject-pre-reserved-word-as-identifier (ISO subclauses 21.3)
  @clause-21.3
  Scenario: [grammar/reject-pre-reserved-word-as-identifier] A word held back for a later edition is reserved now
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN 1 AS ABSTRACT
      """
    Then an exception condition should be raised: 42001

  # gql-compat @ 9de1991, corpus/suite/40-grammar.yaml, case grammar/reject-dangling-edge-pattern (ISO subclauses 16.7)
  @clause-16.7
  Scenario: [grammar/reject-dangling-edge-pattern] An edge pattern with no node after it is not a path pattern
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      MATCH (u:Solo)-[e:LINK]->
      RETURN 1 AS v
      """
    Then an exception condition should be raised: 42001

  # gql-compat @ 9de1991, corpus/suite/40-grammar.yaml, case grammar/reject-match-with-no-pattern (ISO subclauses 14.4)
  @clause-14.4 @clause-16.4
  Scenario: [grammar/reject-match-with-no-pattern] MATCH requires a graph pattern
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      MATCH
      RETURN 1 AS v
      """
    Then an exception condition should be raised: 42001

  # gql-compat @ 9de1991, corpus/suite/40-grammar.yaml, case grammar/reject-adjacent-labels-without-an-operator (ISO subclauses 16.8)
  @clause-16.8
  Scenario: [grammar/reject-adjacent-labels-without-an-operator] Two label names side by side are not a label expression
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      MATCH (x:Solo Other)
      RETURN 1 AS v
      """
    Then an exception condition should be raised: 42001

  # gql-compat @ 9de1991, corpus/suite/40-grammar.yaml, case grammar/reject-double-equals (ISO subclauses 19.3)
  @clause-19.3
  Scenario: [grammar/reject-double-equals] The equality operator is one equals sign
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      MATCH (u:Solo)
      WHERE 1 == 1
      RETURN 1 AS v
      """
    Then an exception condition should be raised: 42001

  # gql-compat @ 9de1991, corpus/suite/40-grammar.yaml, case grammar/reject-unterminated-string-literal (ISO subclauses 21.2)
  @clause-21.2
  Scenario: [grammar/reject-unterminated-string-literal] A quote with no closing quote is not a token
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN 'unterminated AS v
      """
    Then an exception condition should be raised: 42001

  # gql-compat @ 9de1991, corpus/suite/40-grammar.yaml, case grammar/reject-unterminated-bracketed-comment (ISO subclauses 21.3)
  @clause-21.3
  Scenario: [grammar/reject-unterminated-bracketed-comment] A bracketed comment must be closed
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN 1 AS v /* never closed
      """
    Then an exception condition should be raised: 42001

  # gql-compat @ 9de1991, corpus/suite/40-grammar.yaml, case grammar/reject-return-before-match (ISO subclauses 14.3)
  @clause-14.3 @clause-14.10
  Scenario: [grammar/reject-return-before-match] A result statement does not precede the statement it draws from
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN 1 AS v
      MATCH (u:Solo)
      """
    Then an exception condition should be raised: 42001

  # gql-compat @ 9de1991, corpus/suite/40-grammar.yaml, case grammar/reject-property-access-on-a-literal (ISO subclauses 20.11)
  @clause-16.10 @clause-20.11
  Scenario: [grammar/reject-property-access-on-a-literal] A period after a number is not a property reference
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN 1.name AS v
      """
    Then an exception condition should be raised: 42001

  # gql-compat @ 9de1991, corpus/suite/40-grammar.yaml, case optional/gb01/long-identifier (ISO subclauses 21.3)
  @GB01 @clause-21.3
  Scenario: [optional/gb01/long-identifier] An identifier may be longer than the minimum an engine must support
    Given an empty graph
    And having executed:
      """
      INSERT (u:Solo)
      """
    When executing query:
      """
      RETURN 1 AS aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaabbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbccccccccccccccccccccccccccccccccdddddddddddddddddddddddddddddddd
      """
    Then the statement succeeds
