// Source: https://github.com/ldbc/ldbc_snb_bi @ 47dd38b, neo4j/dml/del-Person_knows_Person.cypher.
// Copyright [2020-]2026 Linked Data Benchmark Council, Apache License 2.0 (LICENSE.txt).
// Changes: none.
LOAD CSV FROM 'file:///deletes/dynamic/Person_knows_Person/' + $batch + '/' + $csv_file AS row FIELDTERMINATOR '|'
WITH
  toInteger(row[1]) AS person1Id,
  toInteger(row[2]) AS person2Id
MATCH (:Person {id: person1Id})-[knows:KNOWS]-(:Person {id: person2Id})
DELETE knows
RETURN count(*)
