// Source: https://github.com/ldbc/ldbc_snb_bi @ 47dd38b, neo4j/dml/ins-Person_knows_Person.cypher.
// Copyright [2020-]2026 Linked Data Benchmark Council, Apache License 2.0 (LICENSE.txt).
// Changes: none.
LOAD CSV FROM 'file:///inserts/dynamic/Person_knows_Person/' + $batch + '/' + $csv_file AS row FIELDTERMINATOR '|'
WITH
  datetime(row[0]) AS creationDate,
  toInteger(row[1]) AS person1Id,
  toInteger(row[2]) AS person2Id
MATCH (person1:Person {id: person1Id}), (person2:Person {id: person2Id})
CREATE (person1)-[:KNOWS {creationDate: creationDate}]->(person2)
RETURN count(*)
