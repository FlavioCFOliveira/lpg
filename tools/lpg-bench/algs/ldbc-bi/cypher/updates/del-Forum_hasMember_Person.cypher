// Source: https://github.com/ldbc/ldbc_snb_bi @ 47dd38b, neo4j/dml/del-Forum_hasMember_Person.cypher.
// Copyright [2020-]2026 Linked Data Benchmark Council, Apache License 2.0 (LICENSE.txt).
// Changes: none.
LOAD CSV FROM 'file:///deletes/dynamic/Forum_hasMember_Person/' + $batch + '/' + $csv_file AS row FIELDTERMINATOR '|'
WITH
  toInteger(row[1]) AS forumId,
  toInteger(row[2]) AS personId
MATCH (:Forum {id: forumId})-[hasMember:HAS_MEMBER]->(:Person {id: personId})
DELETE hasMember
RETURN count(*)
