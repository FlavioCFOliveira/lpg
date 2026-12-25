// Source: https://github.com/ldbc/ldbc_snb_bi @ 47dd38b, neo4j/dml/ins-Person_likes_Post.cypher.
// Copyright [2020-]2026 Linked Data Benchmark Council, Apache License 2.0 (LICENSE.txt).
// Changes: none.
LOAD CSV FROM 'file:///inserts/dynamic/Person_likes_Post/' + $batch + '/' + $csv_file AS row FIELDTERMINATOR '|'
WITH
  datetime(row[0]) AS creationDate,
  toInteger(row[1]) AS personId,
  toInteger(row[2]) AS postId
MATCH (person:Person {id: personId}), (post:Post {id: postId})
CREATE (person)-[:LIKES {creationDate: creationDate}]->(post)
RETURN count(*)
