// Source: https://github.com/ldbc/ldbc_snb_bi @ 47dd38b, neo4j/dml/del-Person_likes_Comment.cypher.
// Copyright [2020-]2026 Linked Data Benchmark Council, Apache License 2.0 (LICENSE.txt).
// Changes: none.
LOAD CSV FROM 'file:///deletes/dynamic/Person_likes_Comment/' + $batch + '/' + $csv_file AS row FIELDTERMINATOR '|'
WITH
  toInteger(row[1]) AS personId,
  toInteger(row[2]) AS commentId
MATCH (:Person {id: personId})-[likes:LIKES]->(:Comment {id: commentId})
DELETE likes
RETURN count(*)
