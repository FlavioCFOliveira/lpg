// Source: https://github.com/ldbc/ldbc_snb_bi @ 47dd38b, neo4j/dml/ins-Post_hasCreator_Person.cypher.
// Copyright [2020-]2026 Linked Data Benchmark Council, Apache License 2.0 (LICENSE.txt).
// Changes: none.
LOAD CSV FROM 'file:///inserts/dynamic/Post_hasCreator_Person/' + $batch + '/' + $csv_file AS row FIELDTERMINATOR '|'
WITH
  datetime(row[0]) AS creationDate,
  toInteger(row[1]) AS postId,
  toInteger(row[2]) AS personId
MATCH (post:Post {id: postId}), (person:Person {id: personId})
CREATE (post)-[:HAS_CREATOR {creationDate: creationDate}]->(person)
RETURN count(*)
